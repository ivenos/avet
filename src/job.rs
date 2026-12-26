use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use crate::audio;
use crate::config::{Config, TargetQualityConfig, VideoMode};
use crate::encode::{self, EncodeOptions};
use crate::ffms2::PacketSize;
use crate::hdr::DynamicHdr;
use crate::resume::{CrfCache, DoneFile, SceneEntry, TempDir};
use crate::scanner::Job;
use crate::scene;
use crate::source::{self, Crop, OpenOpts, VideoSource};
use crate::target_quality;
use crate::workers;

pub struct JobContext {
    pub input_dir: PathBuf,
    pub output_dir: PathBuf,
    pub poll: std::time::Duration,
}

/// Clears on its own or on the user's next edit: retried, never marked `.failed`.
#[derive(Debug)]
pub struct Transient;

impl std::fmt::Display for Transient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "clears on its own")
    }
}

impl std::error::Error for Transient {}

/// A tool ended by a signal from outside, which is also how the out-of-memory killer ends one.
#[derive(Debug)]
pub struct Killed;

impl std::fmt::Display for Killed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "stopped from outside")
    }
}

impl std::error::Error for Killed {}

/// `downcast_ref`, not `chain()`: a `.context()` value is not a link there. ENOSPC too.
pub fn is_transient(err: &anyhow::Error) -> bool {
    use std::io::ErrorKind::*;
    if err.downcast_ref::<Transient>().is_some() {
        return true;
    }
    err.chain().filter_map(io_kind).any(|kind| {
        matches!(
            kind,
            StorageFull
                | QuotaExceeded
                | TimedOut
                | StaleNetworkFileHandle
                | NotConnected
                | HostUnreachable
                | NetworkUnreachable
                | NetworkDown
                | ConnectionReset
                | ConnectionAborted
        )
    })
}

/// rabbit_av1 keeps the kind of an I/O error, but not the error as its source.
fn io_kind(cause: &(dyn std::error::Error + 'static)) -> Option<std::io::ErrorKind> {
    match cause.downcast_ref::<std::io::Error>() {
        // std has no kind of its own for it.
        Some(io) if io.raw_os_error() == Some(libc::EHOSTDOWN) => {
            Some(std::io::ErrorKind::HostUnreachable)
        }
        Some(io) => Some(io.kind()),
        None => cause.downcast_ref::<rabbit_av1::Error>()?.io_kind(),
    }
}

struct WorkerCtx<'a> {
    source: &'a Path,
    temp: &'a TempDir,
    config: &'a Config,
    opts: &'a EncodeOptions,
    tq_display_model: Option<Mutex<target_quality::DisplayModel>>,
    tq_gpu_id: Option<u32>,
    gpu_lock: Mutex<()>,
    source_width: u32,
    source_height: u32,
    crf_cache: Option<CrfCache>,
    threads_per_worker: usize,
    stem: &'a str,
    total_chunks: usize,
    total_frames: u64,
    /// Cumulative source byte sizes by frame for the size cap; empty when unused.
    source_byte_index: Vec<u64>,
    done: DoneFile,
    completed_chunks: AtomicUsize,
    completed_frames: AtomicU64,
    resumed_frames: u64,
    encode_started: Instant,
    /// Set when a chunk fails, so queued workers return instead of starting.
    cancel: AtomicBool,
}

pub fn run(job: &Job, ctx: &JobContext) -> Result<()> {
    let started = Instant::now();
    let config = Config::from_file(&job.encode_toml).context(Transient)?;
    // Before indexing and scene detection, which a setup without a GPU would pay every scan.
    let gpu = match &config.target_quality {
        Some(_) => {
            let _doing = crate::status::doing("checking the GPU");
            Some(target_quality::ensure_available().context(Transient)?)
        }
        None => None,
    };

    let stem = job.stem();

    let stable = match wait_for_stable(&job.source_file, stem) {
        Err(e) if !is_transient(&e) => {
            let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), stem);
            let _ = temp.claim_source(&job.source_file, stem);
            return Err(e);
        }
        stable => stable?,
    };
    if ATTEMPTS.stopping() {
        tracing::info!("[{stem}] not starting, avet is stopping");
        return Ok(());
    }
    if !stable {
        tracing::info!("[{stem}] still being written - looking again on the next scan");
        return Ok(());
    }
    tracing::info!("[{stem}] starting {}", job.source_file.display());
    crate::status::source_size(&job.source_file);

    let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), stem);
    temp.claim_source(&job.source_file, stem)?;
    temp.clear_failed();
    let _ = std::fs::remove_file(&temp.delivered_path);
    let mut attempt = ATTEMPTS.start(&temp)?;

    let result = if config.avet.video == VideoMode::Copy {
        run_copy(job, ctx, &config, stem, &temp, started)
    } else {
        run_encode(job, ctx, &config, gpu, stem, &temp, started)
    };
    // The out-of-memory killer takes the encoder rather than avet, and again on every retry.
    if result
        .as_ref()
        .is_err_and(|e| e.downcast_ref::<Killed>().is_some())
    {
        attempt.counts = true;
    }
    result
}

fn run_encode(
    job: &Job,
    ctx: &JobContext,
    config: &Config,
    gpu: Option<target_quality::GpuSelection>,
    stem: &str,
    temp: &TempDir,
    started: Instant,
) -> Result<()> {
    crate::status::activity("reading the source");
    let hdr = crate::hdr::detect(&job.source_file)?;
    if let Some(reason) = hdr.unsupported() {
        bail!(reason);
    }
    let audio_plan = audio::plan(&job.source_file, &config.audio, stem, &temp.path)?;
    for line in audio_plan.summary_lines() {
        tracing::info!("[{stem}] audio {line}");
    }
    audio::check_encoders(&job.source_file, &audio_plan)?;
    let subtitles = crate::subtitle::plan(&job.source_file, &config.subtitles, stem)?;

    let mut video_file = if temp.remux_path.exists() {
        temp.remux_path.clone()
    } else {
        frame_accurate_source(&job.source_file, temp, stem, false)?
    };
    // The page cache lets both share one pass over the source.
    let looks_for_bars = config.avet.crop && !temp.crop_cache.exists() && !temp.index_path.exists();
    let (opened, keyframe_box) = std::thread::scope(|s| {
        let keyframes = looks_for_bars.then(|| s.spawn(|| crate::crop::keyframes(&video_file)));
        let opened = open_indexed(&video_file, &temp.index_path, stem);
        (opened, keyframes.and_then(|k| k.join().ok()))
    });
    let mut video_source = opened?;
    let indexed_file = video_file.clone();
    if video_source.info.rotated_or_mirrored {
        bail!(crate::hdr::ROTATED);
    }
    let mut source_video = probe_source_video(&job.source_file)?;
    if source_video.container == "avi" && video_file != job.source_file {
        source_video.offset_ms = (avi_copy_start(&video_file)? * 1000.0).round() as i64;
    }
    let (fps_num, fps_den) = (source_video.fps_num, source_video.fps_den);
    let mut source_timestamps = video_source.timestamps_ms();
    let transport_packets = if source_video.container == "mpegts" {
        let _doing = crate::status::doing("reading packet times");
        transport_stream_packets(&job.source_file)?
    } else {
        Vec::new()
    };
    if video_file == job.source_file
        && transport_stream_needs_copy(&transport_packets, &source_timestamps, fps_num, fps_den)
    {
        tracing::warn!(
            "[{stem}] the decoder's timestamps do not fit the packets: working from a Matroska copy of the video"
        );
        drop(video_source);
        discard_encode_state(temp)?;
        discard_file(&temp.hdr10plus_path, temp)?;
        video_file = matroska_copy(&job.source_file, temp)?;
        video_source = open_indexed(&video_file, &temp.index_path, stem)?;
        source_timestamps = video_source.timestamps_ms();
    }
    if let Some(shown_fps) = above_60_fps(&source_timestamps) {
        bail!(
            "the video has {shown_fps:.2} frames per second on average, and avet takes up to 60 only: convert the source to 60 fps or less first"
        );
    }
    let counts_fields = source_video.container.contains("mp4") && video_source.has_field_packets();
    if let Some(rate) = corrected_rate(fps_num, fps_den, counts_fields, &source_timestamps) {
        tracing::info!(
            "[{stem}] the file states {:.3} fps, more than the video shows: encoding at {:.3} fps",
            fps_num as f64 / fps_den as f64,
            rate.0 as f64 / rate.1 as f64
        );
        (source_video.fps_num, source_video.fps_den) = rate;
    }
    let (fps_num, fps_den) = (source_video.fps_num, source_video.fps_den);
    let misread_by_ffvship = video_source.info.misread_by_ffvship;
    if misread_by_ffvship && config.target_quality.is_some() {
        tracing::info!(
            "[{stem}] FFVship reads other frames of this source: measured against references"
        );
    }
    let film_runs = pulldown_runs(&source_timestamps);
    let (fps_num, fps_den) = match film_rate(&source_timestamps, &film_runs) {
        Some((num, den)) => {
            tracing::info!(
                "[{stem}] soft telecine: the film frames are encoded at {:.3} fps",
                num as f64 / den as f64
            );
            (num, den)
        }
        None => {
            if !film_runs.is_empty() {
                tracing::info!(
                    "[{stem}] soft telecine in parts of the video: the film frames get even timestamps"
                );
            }
            (fps_num, fps_den)
        }
    };
    if let Some(note) = source::conversion_note(&video_source.decoded, config.target_bit_depth()) {
        tracing::info!("[{stem}] {note}");
    }
    let input_depth = source::output_depth(&video_source.decoded, config.target_bit_depth());
    let source_depth = video_source.decoded.bit_depth;
    let video_info = video_source.info.clone();
    let decode_positions = video_source.decode_positions();
    drop(video_source);

    let threads_per_worker = config
        .encoder_params
        .get("lp")
        .and_then(|v| match v {
            toml::Value::Integer(i) => usize::try_from(*i).ok(),
            toml::Value::String(s) => s.parse().ok(),
            _ => None,
        })
        .filter(|&n| n > 0)
        .unwrap_or(6);

    let fps = fps_num as f64 / fps_den as f64;

    let chroma_center = hdr.chroma_center;
    let hevc_source = hdr.codec_name == "hevc";
    // `ffms2` hands out the RPU of HEVC only, and AV1 has a 10-bit form for profiles 7 and 8 only.
    let dv = config.avet.dv
        && hevc_source
        && input_depth == 10
        && hdr.dv_profile.is_none_or(|p| matches!(p, 7 | 8));
    if config.avet.dv && !hevc_source && hdr.hdr_type == "Dolby Vision" {
        tracing::warn!(
            "[{stem}] HDR: Dolby Vision is only carried from HEVC, not from {}",
            hdr.codec_name
        );
    }
    // Profile 5's base layer is IPT-PQ-C2, an image only once the RPU is applied.
    if hdr.ipt_base_layer() {
        bail!(
            "this Dolby Vision stream (profile {}) has an IPT base layer: its picture exists \
             only with the RPU applied, which avet does not do. Convert the source to HDR10 \
             first, for example with ffmpeg's libplacebo filter.",
            hdr.dv_profile.map_or("unknown".into(), |p| p.to_string())
        );
    }
    match (hdr.dv_profile, hdr.hdr_type.as_str()) {
        (Some(p), _) if dv => {
            tracing::info!("[{stem}] HDR: Dolby Vision profile {p} (carried as AV1 profile 10)")
        }
        (Some(p), _) => {
            tracing::info!("[{stem}] HDR: Dolby Vision profile {p} (RPU dropped, base layer kept)")
        }
        (None, "Dolby Vision") if dv => tracing::warn!(
            "[{stem}] HDR: Dolby Vision of unknown profile (carried as AV1 profile 10)"
        ),
        (None, "Dolby Vision") => tracing::warn!(
            "[{stem}] HDR: Dolby Vision of unknown profile (RPU dropped; the base layer \
             is only a valid picture on profiles 7 and 8)"
        ),
        (None, "HDR10+") => tracing::info!("[{stem}] HDR: HDR10+ (dynamic metadata carried)"),
        (None, "SDR") => {}
        (None, t) => tracing::info!("[{stem}] HDR: {t}"),
    }
    if config.avet.dv
        && hdr.dv_rpu_profile.is_none()
        && crate::hdr::dv_in_another_stream(&job.source_file)?
    {
        tracing::warn!(
            "[{stem}] HDR: Dolby Vision is in a separate video stream: only the base layer is encoded"
        );
    }
    if hdr.hdr10plus && hdr.hdr_type != "HDR10+" {
        tracing::info!("[{stem}] HDR: also HDR10+ (dynamic metadata carried)");
    }
    if hdr.hdr_type != "SDR" && config.avet.bit_depth == Some(8) {
        tracing::warn!(
            "[{stem}] HDR: {} is encoded at bit_depth = 8, which shows banding",
            hdr.hdr_type
        );
    }
    let missing = hdr.missing_static_metadata();
    if !missing.is_empty() {
        tracing::warn!(
            "[{stem}] HDR metadata incomplete - missing: {}",
            missing.join(", ")
        );
    }
    // Only what the source has: a profile's HDR10 encodes keep their fingerprint.
    let dynamic_hdr = DynamicHdr {
        hdr10plus: hdr.hdr10plus,
        dolby_vision: dv && hdr.hdr_type == "Dolby Vision",
    };
    let mut hdr_args = hdr.encoder_args();

    let hdr10plus_frames = if dynamic_hdr.hdr10plus && hevc_source {
        tracing::debug!("[{stem}] HDR10+: reading it from the bitstream");
        let _doing = crate::status::doing("reading HDR10+ metadata");
        match crate::hevc::hdr10plus_frames(&video_file, decode_positions, &temp.hdr10plus_path) {
            Ok(frames) if frames.len() == video_info.num_frames as usize => Some(frames),
            Ok(frames) => {
                tracing::warn!(
                    "[{stem}] HDR10+: the bitstream holds {} pictures, the index {} - using the decoder's values",
                    frames.len(),
                    video_info.num_frames
                );
                None
            }
            Err(e) if is_transient(&e) => return Err(e),
            Err(e) => {
                tracing::warn!(
                    "[{stem}] HDR10+: could not read it from the bitstream - using the decoder's values: {e:#}"
                );
                None
            }
        }
    } else {
        None
    };

    let duration_secs = video_info.num_frames as f64 / fps;
    {
        let _doing = crate::status::doing("checking the colors");
        crate::hdr::refuse_changing_colors(&video_file, duration_secs)?;
    }
    let crop_str: Option<String> = if config.avet.crop {
        crate::crop::detect(
            &video_file,
            duration_secs,
            &temp.crop_cache,
            stem,
            (video_info.width, video_info.height),
            keyframe_box.filter(|_| video_file == indexed_file),
        )?
    } else {
        None
    };
    let deinterlace =
        crate::interlace::detect(&video_file, duration_secs, &temp.interlace_cache, stem)?;

    let (scale_target, crop, scene_vf) = compute_output_params(
        video_info.width,
        video_info.height,
        source_video.sar,
        crop_str.as_deref(),
        config.avet.scale,
        deinterlace,
        stem,
    );
    let source_grain = source_film_grain(
        &video_file,
        &hdr.codec_name,
        config,
        scale_target.is_some(),
        &source_timestamps,
        stem,
    )?;

    let output_height = scale_target
        .map(|(_, h)| h)
        .or(crop.map(|c| c.h))
        .unwrap_or(video_info.height);
    let output_width = scale_target
        .map(|(w, _)| w)
        .or(crop.map(|c| c.w))
        .unwrap_or(video_info.width);
    let num_workers = workers::calculate(
        (video_info.width, video_info.height),
        (output_width, output_height),
        stem,
        threads_per_worker,
    );
    crate::status::describe(
        source_label(
            video_info.height,
            deinterlace.is_some(),
            &source_video.codec,
            &hdr.hdr_type,
            hdr.dv_profile,
        ),
        output_label(output_width, output_height, config),
    );
    let tags: Vec<String> = hdr_args
        .iter()
        .cloned()
        .chain(config.encoder_params.keys().map(|k| format!("--{k}")))
        .collect();
    let colors = untagged_hd_colors(&tags, video_info.height, output_height);
    if !colors.is_empty() {
        tracing::info!(
            "[{stem}] untagged HD source encoded at {output_height} lines: tagged as BT.709"
        );
        hdr_args.extend(colors);
    }

    let auto_keyint: Option<u32> =
        if config.avet.keyint && !config.encoder_params.contains_key("keyint") {
            let ki = (fps * 5.0).round().max(1.0) as u32;
            tracing::info!("[{stem}] auto-keyint: {ki} ({fps:.3} fps, keyframe every ~5s)");
            Some(ki)
        } else {
            None
        };

    let (encoder_fps_num, encoder_fps_den) = reduced_rate(fps_num, fps_den);
    let encode_opts = EncodeOptions {
        hdr_args,
        keyint: auto_keyint,
        scale: scale_target,
        crop,
        deinterlace,
        film_frames: if deinterlace.is_some() {
            film_runs
                .iter()
                .map(|&(first, last)| (first as u64, last as u64))
                .collect()
        } else {
            Vec::new()
        },
        chroma_loc: Some(hdr.chroma_loc()),
        fps_num: encoder_fps_num,
        fps_den: encoder_fps_den,
        target_bit_depth: config.target_bit_depth(),
        dynamic_hdr,
        hdr10plus_frames,
        misread_by_ffvship,
        film_grain: (source_grain == SourceGrain::Carried).then(|| encode::GrainTables {
            source: video_file.clone(),
            index: temp.index_path.clone(),
            dir: temp.chunks_dir.clone(),
        }),
        apply_film_grain: source_grain == SourceGrain::Applied,
        restore_film_grain: config.avet.film_grain && source_grain != SourceGrain::Carried,
    };

    let merged_args = encode::merged_encoder_args(config, &encode_opts);

    let fingerprint = profile_fingerprint(
        config.encoder,
        &fingerprint_args(config, &merged_args),
        &encode_opts,
        &config.scene_detection,
        config.target_quality.as_ref(),
    );
    invalidate_stale_cache(temp, &fingerprint, stem)?;

    // Non-empty, not just present: the fingerprint keeps a crash leftover alive forever.
    let have_scenes = std::fs::metadata(&temp.scenes_path).is_ok_and(|m| m.len() > 0);
    let scenes: Vec<SceneEntry> = if have_scenes {
        tracing::debug!("[{stem}] reusing scenes.json");
        crate::resume::read_scenes(&temp.scenes_path)?
    } else {
        tracing::debug!("[{stem}] scene detection");
        let _doing = crate::status::doing("detecting scenes");
        let gpu_frames = deinterlace.is_none().then_some(scene::GpuFrames {
            crop,
            scale: scale_target,
            bit_depth: source_depth,
        });
        // The page cache lets both share one pass over the source.
        std::thread::scope(|s| -> Result<Vec<SceneEntry>> {
            let tracks = s.spawn(|| {
                audio::extract(
                    &job.source_file,
                    &temp.tracks_path,
                    &audio_plan,
                    &subtitles.extract,
                )
            });
            let (mut scenes, decoder_errors) = scene::detect(
                &video_file,
                &config.scene_detection,
                scene_vf.as_deref(),
                gpu_frames,
                fps,
                stem,
            )?;
            let detected = scenes.last().map_or(0, |s| s.end_frame + 1);
            let gap = (video_info.num_frames as u64).saturating_sub(detected);
            let cut = gap > 0 && leading_frames(&video_file, &source_timestamps, gap)? == gap;
            if cut {
                tracing::info!(
                    "[{stem}] the video starts inside a group of pictures: its first {gap} frames do not decode on their own and are left out"
                );
                shift_scenes(&mut scenes, gap);
            }
            let decoder_errors = crate::ext::tail(&decoder_errors, 20);
            match decoder_errors.as_str() {
                "" => {}
                errors if cut => tracing::debug!("[{stem}] ffmpeg scene detection: {errors}"),
                errors => tracing::warn!("[{stem}] ffmpeg scene detection: {errors}"),
            }
            let kept = crate::resume::write_scenes(&temp.scenes_path, &scenes);
            tracing::info!(
                "[{stem}] {} chunk{}",
                scenes.len(),
                if scenes.len() == 1 { "" } else { "s" }
            );
            let _doing = crate::status::doing("extracting the tracks");
            tracks
                .join()
                .map_err(|_| anyhow::anyhow!("the track extraction panicked"))??;
            kept.map(|()| scenes)
        })?
    };

    // clamp to the index frame count - scene detector may overcount on broken remuxes
    let indexed_frames = video_info.num_frames as u64;
    let mut scenes: Vec<SceneEntry> = scenes
        .into_iter()
        .filter_map(|mut s| {
            if s.start_frame >= indexed_frames {
                tracing::warn!(
                    "[{stem}] dropping scene {} (start {} >= indexed frame count {})",
                    s.index,
                    s.start_frame,
                    indexed_frames
                );
                return None;
            }
            if s.end_frame >= indexed_frames {
                tracing::warn!(
                    "[{stem}] clamping scene {} end_frame {} to {}",
                    s.index,
                    s.end_frame,
                    indexed_frames - 1
                );
                s.end_frame = indexed_frames - 1;
            }
            Some(s)
        })
        .collect();

    // The detector counts decoded frames, the index counts them in the container.
    match scenes.last_mut() {
        None => bail!("scene detection produced no chunks within the source frame count"),
        Some(last) if last.end_frame + 1 < indexed_frames => {
            tracing::warn!(
                "[{stem}] scenes cover {} of {indexed_frames} frames - extending the last chunk to the end",
                last.end_frame + 1
            );
            last.end_frame = indexed_frames - 1;
        }
        Some(_) => {}
    }
    let first_frame = match scenes.first() {
        Some(s)
            if s.start_frame > 0
                && leading_frames(&video_file, &source_timestamps, s.start_frame)?
                    == s.start_frame =>
        {
            s.start_frame
        }
        _ => 0,
    };
    validate_scene_list(&scenes, first_frame, indexed_frames)?;

    let mut shown_timestamps = source_timestamps[first_frame as usize..].to_vec();
    let shown_runs = pulldown_runs(&shown_timestamps);
    even_out(&mut shown_timestamps, &shown_runs);
    let shown_ms = match shown_timestamps.first() {
        Some(&first_ms) if first_frame > 0 && video_file == job.source_file => {
            shown_offset_ms(&job.source_file, first_ms)?
        }
        // The Matroska muxer gives the copy a time zero of its own.
        Some(&first_ms) if first_frame > 0 => {
            source_video.offset_ms + (first_ms - source_timestamps[0]).round() as i64
        }
        // ffprobe takes the first packet's time, and frames shown before that one can decode too.
        Some(&first_ms) if video_file == job.source_file => {
            shown_offset_ms(&job.source_file, first_ms)?.min(source_video.offset_ms)
        }
        _ => source_video.offset_ms,
    };
    let offset_ms = shown_ms.max(0);
    let lead_ms = offset_ms - shown_ms;
    let timestamps = match vfr_timestamps(&shown_timestamps, fps_num, fps_den, stem) {
        Some(ts) => {
            tracing::info!("[{stem}] variable frame rate: keeping the source timestamps");
            write_timestamps(&temp.timestamps_path, &ts, offset_ms)?;
            let header = header_rate(
                &shown_timestamps,
                source_video.r_frame_rate,
                (fps_num, fps_den),
            );
            Some((temp.timestamps_path.as_path(), header))
        }
        None => None,
    };

    let total_chunks = scenes.len();
    let total_frames: u64 = scenes.iter().map(|s| s.frame_count()).sum();

    let summary: Vec<String> = merged_args
        .chunks(2)
        .filter_map(|pair| match pair {
            [k, v] => Some(format!("{}={}", k.trim_start_matches('-'), v)),
            _ => None,
        })
        .collect();
    tracing::info!("[{stem}] encoder args: {}", summary.join(" "));

    let (cropped_width, cropped_height) = encode_opts
        .crop
        .map(|c| (c.w, c.h))
        .unwrap_or((video_info.width, video_info.height));
    let without_cambi;
    let config = match &config.target_quality {
        Some(tq)
            if (tq.max_cambi.is_some() || tq.max_cambi_diff.is_some())
                && output_width.max(output_height) < target_quality::CAMBI_MIN_SIDE =>
        {
            tracing::info!(
                "[{stem}] target quality: {output_width}x{output_height} is too small for CAMBI, so max_cambi and max_cambi_diff are left out"
            );
            let mut c = config.clone();
            if let Some(tq) = c.target_quality.as_mut() {
                tq.max_cambi = None;
                tq.max_cambi_diff = None;
            }
            without_cambi = c;
            &without_cambi
        }
        _ => config,
    };
    sweep_probe_leftovers(&temp.path, stem);
    let (tq_display_model, tq_gpu_id, crf_cache): (
        Option<Mutex<target_quality::DisplayModel>>,
        Option<u32>,
        Option<CrfCache>,
    ) = if let (Some(tq), Some(gpu)) = (&config.target_quality, &gpu) {
        let display_model = target_quality::display_model_for(
            cropped_width,
            cropped_height,
            (video_info.width, video_info.height),
            &encode_opts.hdr_args,
        );
        let display_model = scale_target.map_or(display_model, |size| display_model.scaled(size));
        tracing::info!(
            "[{stem}] target quality: JOD {} floor (display {}, {}, crf {}-{}, {}-{} probes, probe preset {}, max {}% size)",
            tq.jod,
            display_model.describe(),
            gpu.describe(),
            tq.min_crf,
            tq.max_crf,
            tq.min_probes,
            tq.max_probes,
            tq.probe_preset,
            tq.max_encoded_percent
        );
        if let Some(c) = tq.max_cambi {
            tracing::info!("[{stem}] target quality: CAMBI at most {c}");
        }
        if let Some(c) = tq.max_cambi_diff {
            tracing::info!("[{stem}] target quality: CAMBI at most {c} above the encoder input");
        }
        if config.encoder_params.contains_key("crf") {
            tracing::info!(
                "[{stem}] target quality: crf in encoder_params used only as a probe seed"
            );
        }
        (
            Some(Mutex::new(display_model)),
            Some(gpu.id),
            Some(CrfCache::load_or_create(&temp.tq_path)?),
        )
    } else {
        (None, None, None)
    };

    tracing::info!(
        "[{stem}] encoding: {total_chunks} chunk{}, {num_workers} worker(s)",
        if total_chunks == 1 { "" } else { "s" }
    );

    let source_byte_index = if config.target_quality.is_some() {
        let _doing = crate::status::doing("reading packet sizes");
        probe_source_byte_index(&video_file, &temp.index_path, indexed_frames, stem)?
    } else {
        Vec::new()
    };

    let done = DoneFile::load_or_create(&temp.done_path)?;
    let (resumed, pending): (Vec<&SceneEntry>, Vec<&SceneEntry>) = scenes.iter().partition(|s| {
        let chunk_key = s.padded_index();
        done.is_done(&chunk_key, &temp.chunk_path(&chunk_key), s.frame_count())
    });
    let resumed_bytes: u64 = {
        let state = done.state.lock().unwrap();
        resumed
            .iter()
            .filter_map(|s| state.chunks.get(&s.padded_index()))
            .map(|chunk| chunk.size_bytes)
            .sum()
    };
    for scene in &resumed {
        tracing::debug!("[{stem}] chunk {} already done", scene.padded_index());
    }
    if !resumed.is_empty() {
        tracing::info!(
            "[{stem}] resuming: {} of {} chunks done",
            resumed.len(),
            scenes.len()
        );
    }
    let resumed_frames: u64 = resumed.iter().map(|s| s.frame_count()).sum();
    let unmeasured: Vec<&SceneEntry> = match &crf_cache {
        Some(cache) if target_quality::measurable(&encode_opts) => resumed
            .iter()
            .copied()
            .filter(|s| cache.unmeasured(&s.padded_index()))
            .collect(),
        _ => Vec::new(),
    };

    let wctx = WorkerCtx {
        source: &video_file,
        temp,
        config,
        opts: &encode_opts,
        tq_display_model,
        tq_gpu_id,
        gpu_lock: Mutex::new(()),
        source_width: video_info.width,
        source_height: video_info.height,
        crf_cache,
        threads_per_worker,
        stem,
        total_chunks,
        total_frames,
        source_byte_index,
        done,
        completed_chunks: AtomicUsize::new(resumed.len()),
        completed_frames: AtomicU64::new(resumed_frames),
        resumed_frames,
        encode_started: Instant::now(),
        cancel: AtomicBool::new(false),
    };

    crate::status::encoding(
        total_chunks,
        total_frames,
        crate::status::Resumed {
            chunks: resumed.len(),
            frames: resumed_frames,
            bytes: resumed_bytes,
        },
        num_workers,
    );
    let queue = Mutex::new(
        unmeasured
            .into_iter()
            .map(|s| (s, false))
            .chain(pending.into_iter().map(|s| (s, true))),
    );
    let first_err = Mutex::new(None);
    let started_workers = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..num_workers {
            s.spawn(|| {
                crate::status::worker(started_workers.fetch_add(1, Ordering::Relaxed));
                loop {
                    if wctx.cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let Some((scene, encode)) = queue.lock().unwrap().next() else {
                        break;
                    };
                    let work = || {
                        if encode {
                            encode_one(&wctx, scene)
                        } else {
                            measure_finished(&wctx, scene)
                        }
                    };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                        .unwrap_or_else(|panic| {
                            Err(anyhow::anyhow!(
                                "chunk {:05} panicked: {}",
                                scene.index + 1,
                                crate::panic_message(&*panic)
                            ))
                        });
                    crate::status::idle();
                    if let Err(e) = result {
                        wctx.cancel.store(true, Ordering::Relaxed);
                        first_err.lock().unwrap().get_or_insert(e);
                    }
                }
            });
        }
    });
    if let Some(e) = first_err.into_inner().unwrap() {
        return Err(e);
    }

    let mut details = Vec::new();
    let encoded = total_frames - resumed_frames;
    let encode_secs = wctx.encode_started.elapsed().as_secs_f64();
    if encoded > 0 && encode_secs > 0.0 {
        details.push(format!(
            "encoded at {:.1} fps",
            encoded as f64 / encode_secs
        ));
    }
    if let Some(cache) = &wctx.crf_cache {
        details.extend(tq_summary(cache, &scenes));
    }
    let tags = if config.avet.provenance {
        let (profile, bit_rate) =
            crate::provenance::probe_video(&job.source_file).unwrap_or_else(|e| {
                tracing::warn!("[{stem}] provenance leaves out profile and bitrate: {e:#}");
                (None, None)
            });
        let crfs = wctx.crf_cache.as_ref().map(|cache| {
            let mut crfs: Vec<f64> = scenes
                .iter()
                .filter_map(|s| cache.get(&s.padded_index()))
                .collect();
            crfs.sort_by(f64::total_cmp);
            crfs
        });
        let quality = match (&config.target_quality, &wctx.crf_cache, &crfs) {
            (Some(tq), Some(cache), Some(crfs)) => {
                let jods: Vec<f64> = scenes
                    .iter()
                    .filter_map(|s| cache.jod(&s.padded_index()))
                    .collect();
                Some(crate::provenance::quality(tq, crfs, &jods, scenes.len()))
            }
            _ => None,
        };
        let encoder = config
            .encoder
            .context("encoder is required when video is encoded")?;
        let deinterlace = deinterlace.map(|order| format!("{order:?}").to_lowercase());
        Some(crate::provenance::Tags {
            encoder: format!(
                "avet {}, {}",
                crate::VERSION,
                encode::encoder_version(encoder)
            ),
            settings: crate::provenance::video_settings(&crate::provenance::VideoSettings {
                args: &merged_args,
                auto_keyint: auto_keyint.is_some(),
                input_depth,
                crop: encode_opts.crop.map(|c| (c.w, c.h, c.x, c.y)),
                scale: scale_target,
                film_grain: encode_opts.restore_film_grain,
                deinterlace: deinterlace.as_deref(),
                crfs: crfs.as_deref(),
            }),
            quality,
            source: crate::provenance::video_source(&crate::provenance::VideoSource {
                codec: &source_video.codec,
                profile: profile.as_deref(),
                bit_depth: source_depth,
                width: video_info.width,
                height: video_info.height,
                fps: (source_video.fps_num, source_video.fps_den),
                hdr_type: &hdr.hdr_type,
                primaries: hdr.color_primaries,
                bit_rate,
                file_name: &job
                    .source_file
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
            }),
        })
    } else {
        None
    };

    tracing::debug!("[{stem}] merging chunks");
    // Inside the temp dir, so a failure here leaves nothing stranded next to the output.
    let video_only = temp.video_path.clone();
    let chunk_paths: Vec<PathBuf> = scenes
        .iter()
        .map(|s| temp.chunk_path(&s.padded_index()))
        .collect();
    let joined = crate::av1::concat_ivf(&chunk_paths, &video_only).context("merge the chunks")?;
    if joined != total_frames {
        bail!(
            "the joined chunks hold {joined} frames, the chunk list accounts for {total_frames}. \
             Delete the job's temp dir to encode it again from scratch."
        );
    }

    tracing::debug!("[{stem}] processing audio");
    let mut video_args = crate::hdr::mkvmerge_color_args(&merged_args, 0);
    if chroma_center {
        video_args.extend(["--chroma-siting".into(), "0:2,2".into()]);
    }
    // mkvmerge ignores --sync on a track that gets a timestamps file, which carries it instead.
    if timestamps.is_none() && offset_ms != 0 {
        video_args.extend(["--sync".into(), format!("0:{offset_ms}")]);
    }
    let (out_w, out_h) = scale_target
        .or(encode_opts.crop.map(|c| (c.w, c.h)))
        .unwrap_or((video_info.width, video_info.height));
    video_args.extend(source_video.display_args(out_w, out_h));
    let captions = match crate::subtitle::closed_captions(
        &job.source_file,
        &config.subtitles,
        &temp.captions_path,
        offset_ms,
        duration_secs,
        stem,
    ) {
        Ok(captions) => captions,
        Err(e) if is_transient(&e) => return Err(e),
        Err(e) => {
            tracing::warn!("[{stem}] closed captions left out: {e:#}");
            None
        }
    };
    let video = MuxVideo {
        path: &video_only,
        args: video_args,
        timestamps,
        tracks_shift_ms: lead_ms,
        source_shift_ms: lead_ms - source_video.matroska_start_ms,
        chapter_shift_ms: lead_ms - source_video.chapter_start_ms,
        remove: true,
        expected_frames: Some(total_frames),
        reports_read_errors: true,
        tags,
        captions,
    };
    finalize(
        job,
        ctx,
        config,
        temp,
        &audio_plan,
        &subtitles,
        video,
        started,
        &details,
    )
}

fn source_label(
    height: u32,
    interlaced: bool,
    codec: &str,
    hdr_type: &str,
    dv_profile: Option<u32>,
) -> String {
    let scan = if interlaced { 'i' } else { 'p' };
    let hdr = match dv_profile {
        Some(profile) => format!("DV {profile}"),
        None => hdr_type.to_owned(),
    };
    format!(
        "{height}{scan} {} {hdr}",
        crate::provenance::video_codec(codec)
    )
}

fn output_label(width: u32, height: u32, config: &Config) -> String {
    let mut label = format!("AV1 {width}×{height}");
    match &config.target_quality {
        Some(tq) => {
            label.push_str(&format!(" · JOD ≥ {}", tq.jod));
            if let Some(cambi) = tq.max_cambi {
                label.push_str(&format!(" · CAMBI ≤ {cambi}"));
            }
            if let Some(diff) = tq.max_cambi_diff {
                label.push_str(&format!(" · CAMBI ≤ +{diff}"));
            }
        }
        None => {
            if let Some(crf) = encode::arg_value(&config.encoder_args(), "--crf") {
                label.push_str(&format!(" · crf {crf}"));
            }
        }
    }
    label
}

fn tq_summary(cache: &CrfCache, scenes: &[SceneEntry]) -> Option<String> {
    let mut crfs: Vec<f64> = scenes
        .iter()
        .filter_map(|s| cache.get(&s.padded_index()))
        .collect();
    crfs.sort_by(f64::total_cmp);
    let (lowest, highest) = (*crfs.first()?, *crfs.last()?);
    let mut summary = if lowest == highest {
        format!("crf {lowest}")
    } else {
        format!("crf {lowest}-{highest} (median {})", crfs[crfs.len() / 2])
    };
    if let Some(jod) = scenes
        .iter()
        .filter_map(|s| cache.jod(&s.padded_index()))
        .reduce(f64::min)
    {
        summary.push_str(&format!(", lowest JOD {jod:.3}"));
    }
    Some(summary)
}

/// Frames the index counts before the first one ffmpeg decodes, such as the open-GOP leftovers at
/// the start of a cut. The scene detector numbers its frames from after them.
fn leading_frames(source: &Path, timestamps_ms: &[f64], gap: u64) -> Result<u64> {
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
struct TsPacket {
    pts_time: Option<String>,
}

impl TsPacket {
    fn pts(&self) -> Option<f64> {
        self.pts_time.as_deref()?.parse().ok()
    }
}

fn transport_stream_packets(source: &Path) -> Result<Vec<TsPacket>> {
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

fn transport_stream_needs_copy(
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

/// ffmpeg writes a reduced frame rate into the Y4M it hands the encoder.
fn reduced_rate(num: u32, den: u32) -> (u32, u32) {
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

fn spans_match(span_ms: f64, wanted_ms: f64, frame_ms: f64) -> bool {
    (span_ms - wanted_ms).abs() <= (2.0 * frame_ms).max(wanted_ms * 0.005)
}

/// ffmpeg rebases audio to the container start; a stream starts at its key frame, which leading frames are shown before.
fn shown_offset_ms(source: &Path, first_ms: f64) -> Result<i64> {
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

fn shift_scenes(scenes: &mut [SceneEntry], by: u64) {
    for s in scenes {
        s.start_frame += by;
        s.end_frame += by;
    }
}

/// `total_frames` is summed from this list and `validate_output` checks the finished file
/// against that sum, so a gap between two chunks would pass as a complete encode.
fn validate_scene_list(scenes: &[SceneEntry], first_frame: u64, frames: u64) -> Result<()> {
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

struct MuxVideo<'a> {
    /// The merged encode (run), or the source or its Matroska copy (run_copy).
    path: &'a Path,
    args: Vec<String>,
    tracks_shift_ms: i64,
    source_shift_ms: i64,
    chapter_shift_ms: i64,
    /// Timecodes v2 file replacing the encode's constant frame rate, and the source's frame rate.
    timestamps: Option<(&'a Path, (u32, u32))>,
    /// Delete `path` after muxing; true only when it is avet's own temp file.
    remove: bool,
    /// Frames the finished file has to hold; None for `video = copy`.
    expected_frames: Option<u64>,
    /// Whether mkvmerge tells a read error from the end of the source: only its Matroska reader does.
    reports_read_errors: bool,
    /// None for `video = copy` and without `avet.provenance`.
    tags: Option<crate::provenance::Tags>,
    /// None for `video = copy`, which keeps them in the video.
    captions: Option<crate::subtitle::Captions>,
}

fn finalize(
    job: &Job,
    ctx: &JobContext,
    config: &Config,
    temp: &TempDir,
    audio_plan: &audio::AudioPlan,
    subtitles: &crate::subtitle::SubtitlePlan,
    video: MuxVideo<'_>,
    started: Instant,
    details: &[String],
) -> Result<()> {
    let stem = job.stem();
    crate::status::step(crate::status::Step::Audio);
    audio::extract(
        &job.source_file,
        &temp.tracks_path,
        audio_plan,
        &subtitles.extract,
    )?;
    let languages = audio::Languages::probe(&job.source_file)?;

    let final_output = job.output_dir(&ctx.output_dir).join(format!("{stem}.mkv"));
    // An empty file is a leftover, not a result; the scanner ignores it for the same reason.
    match std::fs::metadata(&final_output) {
        Ok(m) if m.len() > 0 => bail!("output already exists: {}", final_output.display()),
        Ok(_) => tracing::warn!("[{stem}] replacing empty {}", final_output.display()),
        Err(_) => {}
    }

    // Into the temp dir first: the next scan reads a half-written output as "already done".
    crate::status::step(crate::status::Step::Mux);
    tracing::debug!("[{stem}] muxing to {}", final_output.display());
    // mkvmerge writes through an existing file, and a stopped publish leaves this name on the output.
    if let Err(e) = std::fs::remove_file(&temp.mux_path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e).with_context(|| format!("remove {}", temp.mux_path.display()));
    }
    let mut sources = audio::Sources::new(audio_plan, subtitles);
    if let Some(title) = languages.title() {
        // mkvmerge reads an argument that starts with @ as a file of options.
        let path = temp.path.join("title.json");
        crate::resume::write_atomic(&path, &serde_json::to_vec(&["--title", title])?)?;
        let mut options = std::ffi::OsString::from("@");
        options.push(&path);
        sources.tracks_options.push(options);
    }
    sources.strip(&job.source_file, &config.avet.strip, subtitles.keeps_ass)?;
    sources.captions = video.captions;
    if config.avet.provenance {
        let name = job
            .source_file
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        if let Some(tags) = &video.tags {
            let path = temp.path.join("tags_video.xml");
            tags.write(&path)?;
            audio::Sources::add_tags(&mut sources.video_options, 0, &path);
        }
        for (tid, tags) in audio_plan.provenance(&name) {
            let path = temp.path.join(format!("tags_audio_{tid}.xml"));
            tags.write(&path)?;
            audio::Sources::add_tags(&mut sources.tracks_options, tid, &path);
        }
    }
    let from_tracks = audio::mux_final(
        video.path,
        &video.args,
        video.timestamps.map(|(path, _)| path),
        &temp.tracks_path,
        &languages.of_tracks(audio_plan, &subtitles.extract),
        &job.source_file,
        languages.video(),
        video.tracks_shift_ms,
        video.source_shift_ms,
        video.chapter_shift_ms,
        &sources,
        &temp.mux_path,
    )?;
    if video.expected_frames.is_none() {
        if !track_types(&temp.mux_path)?.iter().any(|t| t == "video") {
            encode::refuse_lost_video(&job.source_file)?;
        }
        realign_copied_video(
            &job.source_file,
            video.path,
            temp,
            stem,
            from_tracks.as_deref(),
        )?;
    }
    if let Some((_, fps)) = video.timestamps
        && let Err(e) = set_default_duration(&temp.mux_path, fps)
    {
        tracing::warn!("[{stem}] could not set the frame rate in the track header: {e:#}");
    }
    if let Err(e) = crate::mkv::trim_av1_codec_private(&temp.mux_path) {
        tracing::warn!(
            "[{stem}] could not remove frame metadata from the AV1 codec private data: {e:#}"
        );
    }

    if video.remove {
        let _ = std::fs::remove_file(video.path);
    }

    crate::status::step(crate::status::Step::Check);
    tracing::debug!("[{stem}] validating output");
    encode::validate_output(&temp.mux_path, video.expected_frames)?;
    if video.expected_frames.is_none() {
        encode::validate_copied_video(&temp.mux_path, &job.source_file)?;
        if !video.reports_read_errors {
            refuse_short_copy(&job.source_file, temp)?;
        }
    }

    if !temp.source_unchanged(&job.source_file) {
        return Err(anyhow::Error::new(Transient).context(format!(
            "{} changed during the encode",
            job.source_file.display()
        )));
    }
    // mkvmerge does not fsync, and the source is archived right after the rename.
    std::fs::File::open(&temp.mux_path)
        .and_then(|f| f.sync_all())
        .with_context(|| format!("flush {}", temp.mux_path.display()))?;
    let bytes = |path: &Path| std::fs::metadata(path).map_or(0, |m| m.len());
    let (source_bytes, output_bytes) = (bytes(&job.source_file), bytes(&temp.mux_path));
    // Before the rename: the scanner skips an output without the marker and leaves its source.
    temp.mark_delivered(config.avet.keep_temp)?;
    if let Err(e) = publish(&temp.mux_path, &final_output, stem) {
        let _ = std::fs::remove_file(&temp.delivered_path);
        return Err(e);
    }
    // The archived source can sit on another file system, whose rename may reach the disk first.
    sync_dir(&final_output);

    // The chunks go first, before a copy to another disk that a stop could cut
    // short; what is left of the temp dir has the next scan finish the archiving.
    if !config.avet.keep_temp
        && let Err(e) = temp.clear_work()
    {
        tracing::error!(
            "[{stem}] could not clear temp dir {}: {e:#}",
            temp.path.display()
        );
    }
    if let Err(e) = archive_source(job, ctx).and_then(|()| temp.finish_delivery()) {
        tracing::error!(
            "[{stem}] output is in place, but archiving the source failed - trying again on the next scan: {e:#}"
        );
    }

    if output_bytes > source_bytes && format_size(output_bytes) != format_size(source_bytes) {
        tracing::warn!(
            "[{stem}] the output is larger than the source: {} against {}",
            format_size(output_bytes),
            format_size(source_bytes)
        );
    }
    crate::status::finished(source_bytes, output_bytes, started.elapsed().as_secs());
    let summary = done_summary(
        source_bytes,
        output_bytes,
        started.elapsed().as_secs(),
        details,
    );
    tracing::info!("[{stem}] done: {summary}");
    crate::notify::finished(&job.name(), &summary);
    Ok(())
}

fn refuse_finished_output(path: &Path) -> Result<()> {
    match std::fs::metadata(path) {
        Ok(m) if m.len() > 0 => bail!("output already exists: {}", path.display()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("read {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// link(2) fails on a name that exists, where rename(2) replaces it.
fn publish(from: &Path, to: &Path, stem: &str) -> Result<()> {
    for _ in 0..2 {
        match std::fs::hard_link(from, to) {
            Ok(()) => {
                if let Err(e) = std::fs::remove_file(from) {
                    tracing::warn!("[{stem}] could not remove {}: {e}", from.display());
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                refuse_finished_output(to)?;
                std::fs::remove_file(to)
                    .with_context(|| format!("replace empty {}", to.display()))?;
            }
            Err(_) => break,
        }
    }
    rename_unless_finished(from, to)
}

/// For a file system without hard links.
fn rename_unless_finished(from: &Path, to: &Path) -> Result<()> {
    refuse_finished_output(to)?;
    std::fs::rename(from, to)
        .with_context(|| format!("move {} to {}", from.display(), to.display()))
}

fn done_summary(source_bytes: u64, output_bytes: u64, secs: u64, details: &[String]) -> String {
    let mut summary = format!(
        "{} to {}",
        format_size(source_bytes),
        format_size(output_bytes)
    );
    if source_bytes > 0 {
        summary.push_str(&format!(
            " ({:.0}% of the source)",
            output_bytes as f64 * 100.0 / source_bytes as f64
        ));
    }
    summary.push_str(&format!(" in {}", format_duration(secs)));
    for detail in details {
        summary.push_str(", ");
        summary.push_str(detail);
    }
    summary
}

pub fn format_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb < 1000.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.2} GB", mb / 1000.0)
    }
}

pub fn format_duration(secs: u64) -> String {
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m{s:02}s"),
        (h, m, _) => format!("{h}h{m:02}m"),
    }
}

/// An index from another FFmpeg version no longer opens; indexing again keeps the chunks.
fn open_indexed(video_file: &Path, index: &Path, stem: &str) -> Result<VideoSource> {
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
fn frame_accurate_source(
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

fn matroska_copy(source: &Path, temp: &TempDir) -> Result<PathBuf> {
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
fn realign_copied_video(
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

fn first_video_pts(path: &Path) -> Result<Option<f64>> {
    Ok(first_video_times(path)?.first().copied())
}

/// ffprobe gives a video that starts late in an AVI the start of the container, its Matroska copy has the time.
fn avi_copy_start(copy: &Path) -> Result<f64> {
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

fn track_types(path: &Path) -> Result<Vec<String>> {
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

pub fn finish_delivery(job: &Job, ctx: &JobContext) -> Result<()> {
    let stem = job.stem();
    tracing::info!("[{stem}] already encoded - archiving the source");
    let archived = archive_source(job, ctx).and_then(|()| {
        TempDir::for_video(&job.output_dir(&ctx.output_dir), stem).finish_delivery()
    });
    match &archived {
        Ok(()) => RETRIES.clear(job),
        Err(_) => {
            RETRIES.failed(
                job,
                crate::resume::profile_id(&job.encode_toml).as_deref(),
                ctx.poll,
                Instant::now(),
            );
        }
    }
    archived
}

/// Never over an existing file: two seasons can each have an `Episode 01.mkv`.
fn archive_source(job: &Job, ctx: &JobContext) -> Result<()> {
    let processed_dir = crate::scanner::ensure_processed_dir(&ctx.input_dir, &job.rel_dir)?;
    let name = job
        .source_file
        .file_name()
        .context("source has no file name")?;
    let dest = free_path(&processed_dir.join(name))?;

    move_file(&job.source_file, &dest).with_context(|| {
        format!(
            "move source: {} to {}",
            job.source_file.display(),
            dest.display()
        )
    })?;
    if dest.file_name() != Some(name) {
        tracing::info!(
            "[{}] archived as {}, the name was taken",
            job.stem(),
            dest.display()
        );
    }
    remove_emptied_dirs(job);
    Ok(())
}

/// A profile or `processed/` can be a mount of its own, and rename(2) stops at one.
fn move_file(from: &Path, to: &Path) -> Result<()> {
    match std::fs::rename(from, to) {
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {}
        other => return Ok(other?),
    }
    let part = to.with_file_name(crate::scanner::fit_name(
        &to.file_name().unwrap_or_default().to_string_lossy(),
        ".part",
    ));
    let copied = copy_to_new(from, &part).and_then(|()| std::fs::rename(&part, to));
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&part);
        return Err(e).context("copy across file systems");
    }
    sync_dir(to);
    remove_original(from, to)
}

/// `std::fs::copy` opens the target without O_EXCL and so writes through a symlink there.
fn copy_to_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut source = std::fs::File::open(from)?;
    let permissions = source.metadata()?.permissions();
    let _ = std::fs::remove_file(to);
    let mut copy = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(permissions.mode())
        .open(to)?;
    copy.set_permissions(permissions)?;
    std::io::copy(&mut source, &mut copy)?;
    copy.sync_all()
}

fn remove_original(from: &Path, copy: &Path) -> Result<()> {
    match std::fs::remove_file(from) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            let _ = std::fs::remove_file(copy);
            Err(e).context("remove the original after copying it")
        }
        _ => Ok(()),
    }
}

/// Best effort: not every network file system can sync a directory.
fn sync_dir(entry: &Path) {
    if let Some(dir) = entry.parent() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
}

fn remove_emptied_dirs(job: &Job) {
    let Some(profile) = job.encode_toml.parent() else {
        return;
    };
    let mut dir = job.source_file.parent();
    while let Some(d) = dir.filter(|d| *d != profile && d.starts_with(profile)) {
        if std::fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

/// `path` if free, else the same name with a `.2`, `.3`, ... before the extension.
fn free_path(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        return Ok(path.to_path_buf());
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for n in 2..=1000u32 {
        let candidate = dir.join(crate::scanner::fit_name(&stem, &format!(".{n}{ext}")));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    bail!("no free name for {} after 1000 tries", path.display())
}

fn encode_one(w: &WorkerCtx, scene: &SceneEntry) -> Result<()> {
    let chunk_key = scene.padded_index();
    let scene_frames = scene.frame_count();
    crate::status::chunk(scene.index + 1, scene_frames);
    let reference = probe_context(w)
        .map(|ctx| target_quality::Reference::write(&ctx, scene))
        .transpose()?
        .flatten();
    let crf_override = resolve_crf(w, &chunk_key, scene, reference.as_ref())?;

    let overrides = encode::EncodeOverrides {
        crf: crf_override,
        preset: None,
    };
    let chunk = w.temp.chunk_path(&chunk_key);
    let crf = crf_override
        .map(|crf| crf.to_string())
        .or_else(|| encode::arg_value(&w.config.encoder_args(), "--crf").map(str::to_owned));
    crate::status::phase(
        "encoding",
        crf.map_or_else(String::new, |crf| format!("crf {crf}")),
    );
    crate::status::encoder_writes(&chunk, true);
    let t0 = std::time::Instant::now();
    let size_bytes = match &reference {
        // Dolby Vision and HDR10+ come with the source's own frames, so those are read again.
        Some(reference) if !w.opts.dynamic_hdr.any() => {
            encode::encode_reference(reference.path(), scene, &chunk, w.config, w.opts, overrides)?
        }
        _ => encode::encode_chunk(
            w.source,
            &w.temp.index_path,
            scene,
            &chunk,
            w.config,
            w.opts,
            overrides,
        )?,
    };

    let enc_fps = scene_frames as f64 / t0.elapsed().as_secs_f64();
    let size_bytes = if w.opts.restore_film_grain {
        restore_film_grain(w, scene, &chunk, reference.as_ref())?
    } else {
        size_bytes
    };
    w.done.mark_done(&chunk_key, scene_frames, size_bytes)?;
    ATTEMPTS.progressed();

    if let Some(ctx) = probe_context(w) {
        let pct = target_quality::chunk_size_pct(
            size_bytes,
            &w.source_byte_index,
            scene.start_frame,
            scene.end_frame,
        );
        if pct > ctx.tq.max_encoded_percent {
            tracing::warn!(
                "[{}] chunk {chunk_key} came out at {pct:.1}% of the source, over max_encoded_percent",
                w.stem
            );
        }
        record_measured(w, &ctx, scene, &chunk, reference.as_ref())?;
    }

    crate::status::chunk_done(scene_frames, size_bytes);
    let n_chunks = w.completed_chunks.fetch_add(1, Ordering::Relaxed) + 1;
    let n_frames = w
        .completed_frames
        .fetch_add(scene_frames, Ordering::Relaxed)
        + scene_frames;
    let pct = n_frames * 100 / w.total_frames;
    let left = w.total_frames.saturating_sub(n_frames);
    let eta = if left > 0 {
        let secs = left as f64 * w.encode_started.elapsed().as_secs_f64()
            / (n_frames - w.resumed_frames) as f64;
        format!(" - {} left", format_duration(secs.round() as u64))
    } else {
        String::new()
    };
    tracing::debug!(
        "[{}] chunk {n_chunks}/{} - {pct}% - {enc_fps:.1} fps - {:.1} MB{eta}",
        w.stem,
        w.total_chunks,
        size_bytes as f64 / 1e6
    );
    Ok(())
}

fn restore_film_grain(
    w: &WorkerCtx,
    scene: &SceneEntry,
    chunk: &Path,
    reference: Option<&target_quality::Reference>,
) -> Result<u64> {
    let piped = |depth| {
        encode::PipedReference::open(w.source, &w.temp.index_path, scene, w.config, w.opts, depth)
    };
    let reference = reference.map_or(crate::grain::Reference::Pipe(&piped), |reference| {
        crate::grain::Reference::File(reference.path())
    });
    crate::status::phase("measuring", "film grain".into());
    crate::grain::restore(
        &crate::grain::Chunk {
            path: chunk,
            key: &scene.padded_index(),
            first_frame: scene.start_frame,
            work_dir: &w.temp.path,
            threads: w.threads_per_worker,
            stem: w.stem,
        },
        reference,
    )
}

fn measure_finished(w: &WorkerCtx, scene: &SceneEntry) -> Result<()> {
    let Some(ctx) = probe_context(w) else {
        return Ok(());
    };
    crate::status::chunk(scene.index + 1, scene.frame_count());
    tracing::debug!(
        "[{}] chunk {} already done, measuring it",
        w.stem,
        scene.padded_index()
    );
    let reference = target_quality::Reference::write(&ctx, scene)?;
    record_measured(
        w,
        &ctx,
        scene,
        &w.temp.chunk_path(&scene.padded_index()),
        reference.as_ref(),
    )
}

fn record_measured(
    w: &WorkerCtx,
    ctx: &target_quality::ProbeContext,
    scene: &SceneEntry,
    chunk: &Path,
    reference: Option<&target_quality::Reference>,
) -> Result<()> {
    let (Some(cache), Some(jod)) = (
        &w.crf_cache,
        target_quality::measure_final(ctx, scene, chunk, reference),
    ) else {
        return Ok(());
    };
    let chunk_key = scene.padded_index();
    let probed = cache.probed(&chunk_key);
    cache.set_measured(&chunk_key, jod)?;
    if jod < ctx.tq.jod && probed.is_some_and(|p| p >= ctx.tq.jod) {
        tracing::warn!(
            "[{}] chunk {chunk_key} came out at JOD {jod:.3}, under the floor of {} its probe held with {:.3}",
            w.stem,
            ctx.tq.jod,
            probed.unwrap_or(jod)
        );
    }
    Ok(())
}

/// None when target quality is off.
fn probe_context<'a>(w: &'a WorkerCtx) -> Option<target_quality::ProbeContext<'a>> {
    Some(target_quality::ProbeContext {
        source: w.source,
        index: &w.temp.index_path,
        temp_dir: &w.temp.path,
        config: w.config,
        opts: w.opts,
        tq: w.config.target_quality.as_ref()?,
        display_model: w.tq_display_model.as_ref()?,
        gpu_id: w.tq_gpu_id?,
        gpu_lock: &w.gpu_lock,
        source_width: w.source_width,
        source_height: w.source_height,
        n_threads: w.threads_per_worker,
        stem: w.stem,
        source_byte_index: &w.source_byte_index,
    })
}

/// Cached CRF, else probe-and-solve; None when target quality is off.
fn resolve_crf(
    w: &WorkerCtx,
    chunk_key: &str,
    scene: &SceneEntry,
    reference: Option<&target_quality::Reference>,
) -> Result<Option<f64>> {
    let (Some(ctx), Some(cache)) = (probe_context(w), &w.crf_cache) else {
        return Ok(None);
    };
    if let Some(c) = cache.get(chunk_key) {
        tracing::info!("[{}] chunk {chunk_key} using cached target crf {c}", w.stem);
        return Ok(Some(c));
    }

    let res = target_quality::solve_chunk_crf(&ctx, scene, reference)?;

    cache.insert(chunk_key, res.crf, res.jod)?;
    match res.outcome {
        target_quality::SolveOutcome::Met => tracing::info!(
            "[{}] chunk {chunk_key} target crf {} ({}, {:.0}% size)",
            w.stem,
            res.crf,
            res.scores(),
            res.size_pct
        ),
        target_quality::SolveOutcome::CapBinding => tracing::warn!(
            "[{}] chunk {chunk_key} crf {} capped by max_encoded_percent, not every limit held ({}, {:.0}% size)",
            w.stem,
            res.crf,
            res.scores(),
            res.size_pct
        ),
        target_quality::SolveOutcome::FloorUnreachable => tracing::warn!(
            "[{}] chunk {chunk_key} floor unreachable, using crf {} ({})",
            w.stem,
            res.crf,
            res.scores()
        ),
        target_quality::SolveOutcome::ProbesSpent => tracing::warn!(
            "[{}] chunk {chunk_key} used up max_probes before every limit held, using crf {} ({}, {:.0}% size)",
            w.stem,
            res.crf,
            res.scores(),
            res.size_pct
        ),
        target_quality::SolveOutcome::OverCap { floor_held } => tracing::warn!(
            "[{}] chunk {chunk_key} over max_encoded_percent even at the smallest probe, using crf {}{} ({}, {:.0}% size)",
            w.stem,
            res.crf,
            if floor_held {
                ""
            } else {
                ", not every limit held"
            },
            res.scores(),
            res.size_pct
        ),
    }
    Ok(Some(res.crf))
}

/// When a job that failed for a reason that clears on its own is tried again: a poll interval
/// later, then two, then four, at most `MAX_RETRY_POLLS`. An edit of encode.toml ends the wait.
pub struct Retries(Mutex<std::collections::BTreeMap<PathBuf, Retry>>);

pub static RETRIES: Retries = Retries(Mutex::new(std::collections::BTreeMap::new()));

const MAX_RETRY_POLLS: u32 = 60;

struct Retry {
    failures: u32,
    due: Instant,
    profile: Option<String>,
}

impl Retries {
    fn state(&self) -> MutexGuard<'_, std::collections::BTreeMap<PathBuf, Retry>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn due(&self, job: &Job) -> bool {
        self.due_at(job, Instant::now())
    }

    fn due_at(&self, job: &Job, now: Instant) -> bool {
        self.state().get(&job.source_file).is_none_or(|r| {
            now >= r.due || r.profile != crate::resume::profile_id(&job.encode_toml)
        })
    }

    fn failed(
        &self,
        job: &Job,
        profile: Option<&str>,
        poll: std::time::Duration,
        now: Instant,
    ) -> std::time::Duration {
        let mut state = self.state();
        let before = state
            .get(&job.source_file)
            .filter(|r| r.profile.as_deref() == profile)
            .map_or(0, |r| r.failures);
        let wait = poll * (1u32 << before.min(6)).min(MAX_RETRY_POLLS);
        state.insert(
            job.source_file.clone(),
            Retry {
                failures: before + 1,
                due: now + wait,
                profile: profile.map(str::to_owned),
            },
        );
        wait
    }

    pub fn clear(&self, job: &Job) {
        self.state().remove(&job.source_file);
    }
}

const MAX_UNRETURNED_STARTS: u32 = 3;

/// Starts of a job that never returned, counted in its temp dir. Only avet dying with the job leaves one.
pub struct Attempts(Mutex<AttemptState>);

pub static ATTEMPTS: Attempts = Attempts::new();

struct AttemptState {
    stopping: bool,
    /// The running job's counter file and its value before this start.
    current: Option<(PathBuf, u32)>,
}

struct Attempt<'a> {
    attempts: &'a Attempts,
    path: PathBuf,
    counts: bool,
}

impl Attempts {
    const fn new() -> Self {
        Attempts(Mutex::new(AttemptState {
            stopping: false,
            current: None,
        }))
    }

    fn state(&self) -> MutexGuard<'_, AttemptState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(&self, temp: &TempDir) -> Result<Attempt<'_>> {
        let path = temp.attempts_path.clone();
        let mut state = self.state();
        let before: u32 = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        if before >= MAX_UNRETURNED_STARTS {
            // Deleting .failed has to give the file a fresh start.
            let _ = std::fs::remove_file(&path);
            bail!(
                "avet or one of its tools was stopped {before} times in a row while working on this \
                 file, without finishing or failing it. Something takes the job down, such as a crash \
                 in a decoder or the out-of-memory killer; the log before each stop shows how far it got."
            );
        }
        if !state.stopping {
            crate::resume::write_atomic(&path, (before + 1).to_string().as_bytes())
                .context("count the start of the job")?;
            state.current = Some((path.clone(), before));
        }
        Ok(Attempt {
            attempts: self,
            path,
            counts: false,
        })
    }

    fn stopping(&self) -> bool {
        self.state().stopping
    }

    /// A start that finished a chunk doesn't count, as the next one goes on after it.
    fn progressed(&self) {
        if let Some((path, _)) = self.state().current.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// `docker stop` kills what still runs once its timeout is up, which is no crash.
    pub fn stop_requested(&self) {
        let mut state = self.state();
        state.stopping = true;
        if let Some((path, before)) = state.current.take() {
            let _ = crate::resume::write_atomic(&path, before.to_string().as_bytes());
        }
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let mut state = self.attempts.state();
        state.current = None;
        // Ctrl-C reaches the tools of a terminal's process group along with avet.
        if !self.counts || state.stopping {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn handle_failure(
    job: &Job,
    ctx: &JobContext,
    stem: &str,
    err: &anyhow::Error,
    shutting_down: bool,
    profile: Option<&str>,
) {
    let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), stem);
    // A source replaced or gone mid-job is no verdict on the file now in its place.
    let source_moved = !job.source_file.exists()
        || (temp.recorded_id().is_some() && !temp.source_unchanged(&job.source_file));

    let retried = shutting_down
        || source_moved
        || is_transient(err)
        || !mark_failed(job, &temp, stem, err, profile);
    crate::status::failed(&reason(err), retried);
    if !source_moved {
        temp.remove_unfinished_chunks();
    }
    // Still loud - a typo in encode.toml has to be seen - but not a verdict on the file.
    if retried {
        for path in [
            &temp.mux_path,
            &temp.tracks_path,
            &temp.video_path,
            &temp.path.join("realigned.mkv"),
            &temp.remux_path.with_extension("mkv.part"),
        ] {
            let _ = std::fs::remove_file(path);
        }
        let wait = if shutting_down {
            ctx.poll
        } else {
            RETRIES.failed(job, profile, ctx.poll, Instant::now())
        };
        tracing::error!(
            "[{stem}] job failed - retrying {}\n{}",
            retry_when(wait, ctx.poll),
            reason(err)
        );
    } else {
        RETRIES.clear(job);
        tracing::error!(
            "[{stem}] job failed - the source stays, {} keeps the reason\n{err:#}",
            temp.failed_path.display()
        );
        crate::notify::failed(&job.name(), &reason(err));
    }
}

fn mark_failed(
    job: &Job,
    temp: &TempDir,
    stem: &str,
    err: &anyhow::Error,
    profile: Option<&str>,
) -> bool {
    let marked = temp.create_dirs().and_then(|()| {
        if temp.recorded_id().is_none()
            && let Err(e) = crate::resume::source_id(&job.source_file)
                .and_then(|id| crate::resume::write_atomic(&temp.source_id_path, id.as_bytes()))
        {
            tracing::warn!("[{stem}] could not record source path: {e:#}");
        }
        let _ = std::fs::remove_file(&temp.failed_profile_path);
        if let Some(profile) = profile
            && let Err(e) =
                crate::resume::write_atomic(&temp.failed_profile_path, profile.as_bytes())
        {
            tracing::warn!("[{stem}] could not record the profile of the failure: {e:#}");
        }
        crate::resume::write_atomic(&temp.failed_path, format!("{err:#}").as_bytes())
    });
    if let Err(e) = &marked {
        tracing::warn!("[{stem}] could not write failure marker: {e:#}");
    }
    marked.is_ok()
}

fn reason(err: &anyhow::Error) -> String {
    let marker = Transient.to_string();
    err.chain()
        .map(ToString::to_string)
        .filter(|link| *link != marker)
        .collect::<Vec<_>>()
        .join(": ")
}

fn retry_when(wait: std::time::Duration, poll: std::time::Duration) -> String {
    if wait > poll {
        format!("in {}", format_duration(wait.as_secs()))
    } else {
        "on the next scan".into()
    }
}

/// A copy that ends early at the same place twice is no read error.
fn refuse_short_copy(source: &Path, temp: &TempDir) -> Result<()> {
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

fn run_copy(
    job: &Job,
    ctx: &JobContext,
    config: &Config,
    stem: &str,
    temp: &TempDir,
    started: Instant,
) -> Result<()> {
    crate::status::copying();
    let ignored = ignored_video_opts(&config.avet);
    if !ignored.is_empty() {
        tracing::warn!("[{stem}] video = copy: ignoring {}", ignored.join(", "));
    }

    let audio_plan = audio::plan(&job.source_file, &config.audio, stem, &temp.path)?;
    for line in audio_plan.summary_lines() {
        tracing::info!("[{stem}] audio {line}");
    }
    audio::check_encoders(&job.source_file, &audio_plan)?;
    let subtitles = crate::subtitle::plan(&job.source_file, &config.subtitles, stem)?;

    tracing::debug!("[{stem}] copy video, processing audio");
    let source_video = probe_source_video(&job.source_file)?;
    crate::status::describe(
        crate::provenance::video_codec(&source_video.codec),
        "video copied".into(),
    );
    if source_video.container == "mpegts" {
        let _doing = crate::status::doing("indexing");
        source::check_copied_times(&job.source_file)?;
    }
    let (source_shift_ms, chapter_shift_ms) = (
        -source_video.matroska_start_ms,
        -source_video.chapter_start_ms,
    );
    // mkvmerge puts the B-frames of H.264 in an AVI in order itself, and drops those of MPEG-4.
    let video_file = if source_video.codec == "h264" {
        job.source_file.clone()
    } else {
        frame_accurate_source(&job.source_file, temp, stem, true)?
    };
    let args = if video_file == job.source_file && source_video.container.contains("mp4") {
        match crate::subtitle::identify(&video_file, "video")?.first() {
            Some(track) => crate::hdr::mp4_color_args(&video_file, track.id as u32)?,
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let video = MuxVideo {
        path: &video_file,
        args,
        timestamps: None,
        tracks_shift_ms: 0,
        source_shift_ms,
        chapter_shift_ms,
        remove: false,
        expected_frames: None,
        reports_read_errors: source_video.container.contains("matroska")
            || video_file != job.source_file,
        tags: None,
        captions: None,
    };
    finalize(
        job,
        ctx,
        config,
        temp,
        &audio_plan,
        &subtitles,
        video,
        started,
        &[],
    )
}

fn ignored_video_opts(a: &crate::config::AvetConfig) -> Vec<&'static str> {
    let mut v = Vec::new();
    if a.crop {
        v.push("crop");
    }
    if a.keyint {
        v.push("keyint");
    }
    if a.scale.is_some() {
        v.push("scale");
    }
    if a.bit_depth.is_some() {
        v.push("bit_depth");
    }
    if a.film_grain {
        v.push("film_grain");
    }
    v
}

/// Players and FFVship guess the colors of an untagged picture from its height, BT.709 above 650 lines.
fn untagged_hd_colors(hdr_args: &[String], source_height: u32, output_height: u32) -> Vec<String> {
    let tagged = |flag: &str| hdr_args.iter().any(|a| a == flag);
    if source_height <= 650 || output_height > 650 || tagged("--matrix-coefficients") {
        return Vec::new();
    }
    [
        "--color-primaries",
        "--transfer-characteristics",
        "--matrix-coefficients",
    ]
    .into_iter()
    .filter(|flag| !tagged(flag))
    .flat_map(|flag| [flag.to_string(), "1".to_string()])
    .collect()
}

/// `(scale_target, crop, scene_vf)`. Crop is in source space and runs before the scale.
fn compute_output_params(
    src_w: u32,
    src_h: u32,
    sar: Option<(u32, u32)>,
    crop_str: Option<&str>,
    target_height: Option<u32>,
    deinterlace: Option<crate::interlace::FieldOrder>,
    stem: &str,
) -> (Option<(u32, u32)>, Option<Crop>, Option<String>) {
    // Once, here: Y4M writer, detection filter and FFVship all read this rectangle.
    let src_crop = crop_str
        .and_then(Crop::from_str)
        .and_then(|c| {
            let n = c.normalized(src_w, src_h);
            if n.is_none() {
                tracing::warn!(
                    "[{stem}] ignoring crop {}:{}:{}:{} - does not fit {src_w}x{src_h}",
                    c.w,
                    c.h,
                    c.x,
                    c.y
                );
            }
            n
        })
        // SVT-AV1 drops an odd last column or row itself; doing it here keeps every stage aligned.
        .or_else(|| {
            let even = Crop {
                w: src_w & !1,
                h: src_h & !1,
                x: 0,
                y: 0,
            };
            ((even.w, even.h) != (src_w, src_h)).then(|| {
                tracing::info!(
                    "[{stem}] odd frame size {src_w}x{src_h}: encoding {}x{}",
                    even.w,
                    even.h
                );
                even
            })
        });

    // Interlaced 4:2:0 alternates fields by chroma row, so a crop from row 2 would swap them.
    let src_crop = match (src_crop, deinterlace) {
        (Some(c), Some(_)) if c.y % 4 == 2 && c.h > 2 => Some(Crop {
            y: c.y + 2,
            h: c.h - 2,
            ..c
        }),
        (c, _) => c,
    };

    let (eff_w, eff_h) = match src_crop {
        Some(c) => (c.w, c.h),
        None => (src_w, src_h),
    };

    let scale_target = target_height
        .and_then(|th| fit_scale(eff_w, eff_h, sar, th))
        .inspect(|(tw, th)| tracing::info!("[{stem}] auto-scale: {eff_w}x{eff_h} to {tw}x{th}"));

    let scene_vf = build_scene_vf(src_crop, deinterlace, scale_target);

    (scale_target, src_crop, scene_vf)
}

/// ffmpeg -vf filter for scene detection, in the order the encode pipe applies them.
fn build_scene_vf(
    crop: Option<Crop>,
    deinterlace: Option<crate::interlace::FieldOrder>,
    scale_target: Option<(u32, u32)>,
) -> Option<String> {
    let filters: Vec<String> = [
        crop.map(|c| c.to_filter()),
        deinterlace.map(|d| d.filter().to_string()),
        scale_target.map(|(w, h)| format!("scale={w}:{h}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!filters.is_empty()).then(|| filters.join(","))
}

/// A format such as 1080p is the 16:9 frame of BT.709, and a wider picture fills it at full width.
fn fit_scale(w: u32, h: u32, sar: Option<(u32, u32)>, target: u32) -> Option<(u32, u32)> {
    let (n, d) = sar
        .filter(|&(n, d)| n > 0 && d > 0)
        .map_or((1, 1), |(n, d)| (u64::from(n), u64::from(d)));
    let (w64, h64) = (u64::from(w), u64::from(h));
    let th = round_down_even(target);
    let by_height = (h > target).then(|| {
        let tw = (w64 * u64::from(th) + h64 / 2) / h64;
        (round_down_even(tw as u32), th)
    });
    let max_shown_w = (u64::from(th) * 16 + 4) / 9;
    let wider_than_frame = w64 * n * 9 > h64 * d * 16 && w64 * n > max_shown_w * d;
    let by_width = wider_than_frame.then(|| {
        let tw = round_down_even((max_shown_w * d / n) as u32).max(2);
        let out_h = (h64 * u64::from(tw) + w64) / (2 * w64) * 2;
        (tw, (out_h as u32).max(2))
    });
    match (by_height, by_width) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn round_down_even(v: u32) -> u32 {
    v & !1
}

/// How an AV1 source's film grain, which is left out of the pictures, reaches the encoder.
#[derive(Debug, PartialEq)]
enum SourceGrain {
    Absent,
    /// From a table per chunk, in place of the profile's film grain.
    Carried,
    /// In the picture, where the encoder takes it like the grain of any other source.
    Applied,
}

fn source_film_grain(
    video_file: &Path,
    codec: &str,
    config: &Config,
    scaled: bool,
    timestamps_ms: &[f64],
    stem: &str,
) -> Result<SourceGrain> {
    if codec != "av1" {
        return Ok(SourceGrain::Absent);
    }
    let Some(header) = crate::av1::source_sequence_header(video_file)? else {
        tracing::warn!(
            "[{stem}] no AV1 sequence header in the first packet, so the encoder takes any film grain of the source for noise"
        );
        return Ok(SourceGrain::Absent);
    };
    if !header.film_grain {
        return Ok(SourceGrain::Absent);
    }
    // AV1 synthesizes film grain at the size of the frame it lands on.
    if scaled {
        tracing::info!("[{stem}] film grain: the source's own is scaled as part of the picture");
        return Ok(SourceGrain::Applied);
    }
    if !crate::av1::frames_apply_film_grain(video_file, timestamps_ms)? {
        tracing::info!("[{stem}] film grain: none in the sampled frames of the source");
        return Ok(SourceGrain::Applied);
    }
    let replaced: Vec<String> = encode::SOURCE_GRAIN_REPLACES
        .iter()
        .filter(|key| config.encoder_params.contains_key(**key))
        .map(|key| format!("encoder_params.{key}"))
        .chain(
            config
                .avet
                .film_grain
                .then(|| "avet.film_grain".to_string()),
        )
        .collect();
    tracing::info!(
        "[{stem}] film grain: the source's own is carried over{}",
        if replaced.is_empty() {
            String::new()
        } else {
            format!(" in place of {}", replaced.join(" and "))
        }
    );
    Ok(SourceGrain::Carried)
}

/// The crf under target_quality only seeds the probe search, and avet adds `--lp` on a single CPU.
fn fingerprint_args(config: &Config, merged_args: &[String]) -> Vec<String> {
    let mut args = merged_args.to_vec();
    if config.target_quality.is_some() {
        args = without_arg(&args, "--crf");
    }
    if !config.encoder_params.contains_key("lp") {
        args = without_arg(&args, "--lp");
    }
    args
}

/// The args without one `--flag value` pair.
fn without_arg(args: &[String], flag: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut skip = false;
    for (i, a) in args.iter().enumerate() {
        if skip {
            skip = false;
            continue;
        }
        if a == flag && i + 1 < args.len() {
            skip = true;
            continue;
        }
        out.push(a.clone());
    }
    out
}

fn profile_fingerprint(
    encoder: Option<crate::config::Encoder>,
    merged_args: &[String],
    opts: &EncodeOptions,
    scene_cfg: &crate::config::SceneDetectionConfig,
    tq: Option<&TargetQualityConfig>,
) -> String {
    // Without `..`, so a new field has to be placed; the skipped ones are in `merged_args` or follow from the source.
    let EncodeOptions {
        hdr_args: _,
        keyint: _,
        chroma_loc: _,
        scale,
        crop,
        deinterlace,
        film_frames,
        fps_num,
        fps_den,
        target_bit_depth,
        dynamic_hdr,
        hdr10plus_frames,
        misread_by_ffvship,
        film_grain,
        apply_film_grain,
        restore_film_grain,
    } = opts;
    let mut parts = vec![
        format!("{encoder:?}"),
        merged_args.join(" "),
        format!("{scale:?}"),
        format!("{crop:?}"),
        format!("{target_bit_depth:?}"),
        // The chunks' IVF time base, which concat_ivf requires to match.
        format!("fps={fps_num}/{fps_den}"),
        format!("scene_detection {}", changed_fields(scene_cfg)),
        tq.map_or_else(String::new, |tq| {
            format!("target_quality {}", changed_fields(tq))
        }),
    ];
    if let Some(order) = deinterlace {
        parts.push(format!("deinterlace={order:?}"));
    }
    if !film_frames.is_empty() {
        parts.push(format!("film_frames={film_frames:?}"));
    }
    if *misread_by_ffvship {
        parts.push("misread_by_ffvship".to_string());
    }
    if film_grain.is_some() {
        parts.push("source_film_grain".to_string());
    }
    if *apply_film_grain {
        parts.push("apply_film_grain".to_string());
    }
    if *restore_film_grain {
        parts.push("restore_film_grain".to_string());
    }
    if dynamic_hdr.any() {
        parts.push(format!("{dynamic_hdr:?}"));
        // The bitstream values and the decoder's fallback are not the same metadata.
        parts.push(format!(
            "hdr10plus_bitstream={}",
            hdr10plus_frames.is_some()
        ));
    }
    format!("{:016x}", crate::resume::stable_hash(&parts.join("|")))
}

/// Only the fields off their default, so a key a later release adds keeps every fingerprint.
fn changed_fields<T: serde::Serialize + Default>(value: &T) -> String {
    let fields = |v: &T| match serde_json::to_value(v) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    let default = fields(&T::default());
    fields(value)
        .into_iter()
        .filter(|(key, v)| default.get(key) != Some(v))
        .map(|(key, v)| format!("{key}={v}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A probe killed mid-run leaves its encode behind, and nothing else in the temp dir's
/// housekeeping knows those names.
fn sweep_probe_leftovers(dir: &Path, stem: &str) {
    const PREFIXES: [&str; 5] = [
        "probe_",
        "cvvdp_",
        "cambi_",
        target_quality::Reference::PREFIX,
        crate::grain::PREFIX,
    ];

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if PREFIXES.iter().any(|p| name.starts_with(p))
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::debug!("[{stem}] removed {removed} leftover probe file(s)");
    }
}

/// Index and crop cache survive a profile change; they depend only on the source.
fn invalidate_stale_cache(temp: &TempDir, fingerprint: &str, stem: &str) -> Result<()> {
    let prev = match std::fs::read_to_string(&temp.fingerprint_path) {
        Ok(prev) => Some(prev),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(e).with_context(|| format!("read {}", temp.fingerprint_path.display()));
        }
    };
    if prev.as_deref() == Some(fingerprint) {
        return Ok(());
    }
    if prev.is_some() {
        tracing::warn!("[{stem}] encode profile changed, discarding cached scenes and chunks");
        // A leftover that survives would be resumed under the new fingerprint.
        discard_encode_state(temp)?;
    }
    crate::resume::write_atomic(&temp.fingerprint_path, fingerprint.as_bytes())
}

fn discard_encode_state(temp: &TempDir) -> Result<()> {
    discard_file(&temp.scenes_path, temp)?;
    discard_file(&temp.done_path, temp)?;
    discard_file(&temp.tq_path, temp)?;
    if let Err(e) = std::fs::remove_dir_all(&temp.chunks_dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e)
            .with_context(|| format!("discard the stale state in {}", temp.path.display()));
    }
    temp.create_dirs()
}

fn discard_file(path: &Path, temp: &TempDir) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("discard the stale state in {}", temp.path.display()))
        }
        _ => Ok(()),
    }
}

/// Size and mtime are checked every 3 s: NFS caches attributes for `acregmin`, so a
/// shorter look at the size alone reads the same value twice.
fn wait_for_stable(path: &Path, stem: &str) -> Result<bool> {
    const TIMEOUT_SECS: u64 = 300;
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
fn copied(path: &Path, state: FileState, stem: &str) -> Result<bool> {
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
fn probe_source_byte_index(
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

/// Frames per second over the time they play, when above the 60 that the supported sources allow.
fn above_60_fps(ts: &[f64]) -> Option<f64> {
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
fn corrected_rate(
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
fn vfr_timestamps(ts: &[f64], fps_num: u32, fps_den: u32, stem: &str) -> Option<Vec<f64>> {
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
fn pulldown_runs(ts: &[f64]) -> Vec<(usize, usize)> {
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

fn even_out(ts: &mut [f64], runs: &[(usize, usize)]) {
    for &(first, last) in runs {
        let n = last + 1 - first;
        let (start, end) = (ts[first], ts[last + 1]);
        for m in 1..n {
            ts[first + m] = start + (end - start) * m as f64 / n as f64;
        }
    }
}

/// The film's rate, when every frame of the video fits it once the runs are evened out.
fn film_rate(ts: &[f64], runs: &[(usize, usize)]) -> Option<(u32, u32)> {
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
fn header_rate(ts: &[f64], steps_at: Option<(u32, u32)>, average: (u32, u32)) -> (u32, u32) {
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
fn set_default_duration(path: &Path, (num, den): (u32, u32)) -> Result<()> {
    let ns = (1_000_000_000 * u64::from(den) + u64::from(num) / 2) / u64::from(num);
    let mut cmd = crate::ext::mkvpropedit();
    cmd.arg(path)
        .args(["--edit", "track:v1", "--set"])
        .arg(format!("default-duration={ns}"));
    crate::ext::mkvmerge_output(&mut cmd, 300, "mkvpropedit")?;
    Ok(())
}

fn write_timestamps(path: &Path, ts: &[f64], offset_ms: i64) -> Result<()> {
    use std::fmt::Write;
    let mut text = String::from("# timestamp format v2\n");
    for t in ts {
        let _ = writeln!(text, "{:.3}", t + offset_ms as f64);
    }
    crate::resume::write_atomic(path, text.as_bytes())
}

/// What the video stream needs beyond its frames to play back where and how it did.
#[derive(Debug, PartialEq)]
struct SourceVideo {
    fps_num: u32,
    fps_den: u32,
    r_frame_rate: Option<(u32, u32)>,
    /// First frame after the container start, which ffmpeg rebases the audio to.
    offset_ms: i64,
    /// mkvmerge reads a Matroska source's own tracks and chapters without that rebase.
    matroska_start_ms: i64,
    chapter_start_ms: i64,
    sar: Option<(u32, u32)>,
    container: String,
    codec: String,
}

impl SourceVideo {
    fn display_args(&self, width: u32, height: u32) -> Vec<String> {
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

fn probe_source_video(source: &Path) -> Result<SourceVideo> {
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

fn parse_fps(rate: &str) -> Result<(u32, u32)> {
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
mod tests;

#[cfg(test)]
mod failure_class_tests;

#[cfg(test)]
mod output_param_tests;

#[cfg(test)]
mod lifecycle_tests;
