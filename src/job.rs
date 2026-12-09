use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use crate::audio;
use crate::config::{Config, Encoder, TargetQualityConfig, VideoMode};
use crate::encode::{self, EncodeOptions};
use crate::ffms2::{self, Crop, PixelSubsampling};
use crate::hdr::DynamicHdr;
use crate::resume::{CrfCache, DoneFile, SceneEntry, TempDir};
use crate::scanner::Job;
use crate::scene;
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
    err.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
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
    })
}

struct WorkerCtx<'a> {
    source: &'a Path,
    temp: &'a TempDir,
    config: &'a Config,
    opts: &'a EncodeOptions,
    tq_display_model: Option<Mutex<target_quality::DisplayModel>>,
    source_rgb: bool,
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
        Some(_) => Some(target_quality::ensure_available().context(Transient)?),
        None => None,
    };

    let stem = job.stem();

    let stable = wait_for_stable(&job.source_file, stem)?;
    if ATTEMPTS.stopping() {
        tracing::info!("[{stem}] not starting, avet is stopping");
        return Ok(());
    }
    if !stable {
        tracing::info!("[{stem}] still being written - looking again on the next scan");
        return Ok(());
    }
    tracing::info!("[{stem}] starting {}", job.source_file.display());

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
    let audio_plan = audio::plan(&job.source_file, &config.audio, stem)?;
    for line in audio_plan.summary_lines() {
        tracing::info!("[{stem}] audio {line}");
    }
    audio::check_encoders(&job.source_file, &audio_plan)?;
    let subtitles = crate::subtitle::plan(
        &job.source_file,
        &config.subtitles,
        audio_plan.probe(),
        stem,
    )?;

    let mut video_file = if temp.remux_path.exists() {
        temp.remux_path.clone()
    } else {
        frame_accurate_source(&job.source_file, temp, stem)?
    };
    let mut video_source = open_indexed(&video_file, &temp.index_path, stem)?;
    let source_video = probe_source_video(&job.source_file)?;
    let (fps_num, fps_den) = (source_video.fps_num, source_video.fps_den);
    let mut source_timestamps = video_source.timestamps_ms()?;
    let transport_packets = if source_video.container == "mpegts" {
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
        source_timestamps = video_source.timestamps_ms()?;
    }
    let linear_decode = reads_linearly(&source_video, &source_timestamps, &transport_packets);
    if linear_decode {
        tracing::info!("[{stem}] FFMS2 cannot seek in this source: decoding it from the start");
    }
    for note in ffms2::conversion_notes(&video_source.decoded, config.target_bit_depth()) {
        tracing::info!("[{stem}] {note}");
    }
    let input_depth = ffms2::output_depth(&video_source.decoded, config.target_bit_depth());
    let source_depth = video_source.decoded.bit_depth;
    let video_info = video_source.info.clone();
    let subsampling = video_source.decoded.subsampling;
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
    let num_workers = workers::calculate(&video_info, stem, threads_per_worker);

    let fps = fps_num as f64 / fps_den as f64;

    // The encoders refuse more than 240 or, the HDR fork, 480 fps, so they get a fraction and the timestamps the rest.
    let max_fps = if config.encoder == Some(Encoder::SvtAv1Hdr) {
        480.0
    } else {
        240.0
    };
    let fps_divisor = if fps > max_fps {
        (fps / max_fps).ceil() as u32
    } else {
        1
    };

    let hdr = crate::hdr::detect(&job.source_file)?;
    let chroma_center = hdr.chroma_center;
    let source_rgb = hdr.rgb;
    let hevc_source = hdr.codec_name == "hevc";
    // FFMS2 hands out the RPU of HEVC only, and AV1 has a form for profiles 7 and 8 only.
    let dv = config.avet.dv && hevc_source && hdr.dv_profile.is_none_or(|p| matches!(p, 7 | 8));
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
        tracing::info!("[{stem}] HDR10+: reading it from the bitstream");
        match crate::hevc::hdr10plus_frames(&video_file, &temp.hdr10plus_path) {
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
    crate::hdr::refuse_changing_colors(&video_file, duration_secs)?;
    let visible = source_video.visible(video_info.width, video_info.height);
    let crop_str: Option<String> = if config.avet.crop {
        crate::crop::detect(&video_file, duration_secs, &temp.crop_cache, stem, visible)?
    } else {
        None
    };
    let crop_str = crop_str.or_else(|| {
        let whole = Crop {
            w: video_info.width,
            h: video_info.height,
            x: 0,
            y: 0,
        };
        (visible != whole).then(|| {
            tracing::info!(
                "[{stem}] the container crops the picture to {}x{} at {},{}",
                visible.w,
                visible.h,
                visible.x,
                visible.y
            );
            visible.to_filter()
        })
    });
    let deinterlace =
        crate::interlace::detect(&video_file, duration_secs, &temp.interlace_cache, stem)?;
    if let Some(mirror) = video_info.orientation.mirror {
        tracing::info!(
            "[{stem}] the display matrix mirrors the picture, so the frames get {}",
            mirror.filter()
        );
    }

    let (scale_target, crop, scene_vf) = compute_output_params(
        video_info.width,
        video_info.height,
        crop_str.as_deref(),
        config.avet.scale,
        deinterlace,
        subsampling,
        stem,
    );

    let output_height = scale_target
        .map(|(_, h)| h)
        .or(crop.map(|c| c.h))
        .unwrap_or(video_info.height);
    let tags: Vec<String> = hdr_args
        .iter()
        .cloned()
        .chain(config.encoder_params.keys().map(|k| format!("--{k}")))
        .collect();
    let colors = untagged_hd_colors(&tags, hdr.not_yuv, video_info.height, output_height);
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

    let (encoder_fps_num, encoder_fps_den) = reduced_rate(fps_num, fps_den * fps_divisor);
    let encode_opts = EncodeOptions {
        hdr_args,
        keyint: auto_keyint,
        scale: scale_target,
        crop,
        deinterlace,
        mirror: video_info.orientation.mirror,
        chroma_loc: Some(hdr.chroma_loc()),
        fps_num: encoder_fps_num,
        fps_den: encoder_fps_den,
        target_bit_depth: config.target_bit_depth(),
        dynamic_hdr,
        hdr10plus_frames,
        linear_decode,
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
        tracing::info!("[{stem}] reusing scenes.json");
        crate::resume::read_scenes(&temp.scenes_path)?
    } else {
        tracing::info!("[{stem}] scene detection");
        let mut scenes = scene::detect(
            &video_file,
            &config.scene_detection,
            scene_vf.as_deref(),
            fps,
            stem,
        )?;
        let detected = scenes.last().map_or(0, |s| s.end_frame + 1);
        let gap = (video_info.num_frames as u64).saturating_sub(detected);
        if gap > 0 && leading_frames(&video_file, &source_timestamps, gap)? == gap {
            tracing::info!(
                "[{stem}] the first {gap} frames do not decode on their own and are left out: scene cuts move by as many"
            );
            shift_scenes(&mut scenes, gap);
        }
        crate::resume::write_scenes(&temp.scenes_path, &scenes)?;
        tracing::info!(
            "[{stem}] {} chunk{}",
            scenes.len(),
            if scenes.len() == 1 { "" } else { "s" }
        );
        scenes
    };

    // clamp to FFMS2 frame count - scene detector may overcount on broken remuxes
    let ffms2_frames = video_info.num_frames as u64;
    let mut scenes: Vec<SceneEntry> = scenes
        .into_iter()
        .filter_map(|mut s| {
            if s.start_frame >= ffms2_frames {
                tracing::warn!(
                    "[{stem}] dropping scene {} (start {} >= FFMS2 frame count {})",
                    s.index,
                    s.start_frame,
                    ffms2_frames
                );
                return None;
            }
            if s.end_frame >= ffms2_frames {
                tracing::warn!(
                    "[{stem}] clamping scene {} end_frame {} to {}",
                    s.index,
                    s.end_frame,
                    ffms2_frames - 1
                );
                s.end_frame = ffms2_frames - 1;
            }
            Some(s)
        })
        .collect();

    // The detector counts decoded frames, FFMS2 counts them in the container.
    match scenes.last_mut() {
        None => bail!("scene detection produced no chunks within the source frame count"),
        Some(last) if last.end_frame + 1 < ffms2_frames => {
            tracing::warn!(
                "[{stem}] scenes cover {} of {ffms2_frames} frames - extending the last chunk to the end",
                last.end_frame + 1
            );
            last.end_frame = ffms2_frames - 1;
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
    validate_scene_list(&scenes, first_frame, ffms2_frames)?;

    let shown_timestamps = &source_timestamps[first_frame as usize..];
    let offset_ms = match shown_timestamps.first() {
        Some(&first_ms) if first_frame > 0 && video_file == job.source_file => {
            shown_offset_ms(&job.source_file, first_ms)?
        }
        // The Matroska muxer gives the copy a time zero of its own.
        Some(&first_ms) if first_frame > 0 => {
            source_video.offset_ms + (first_ms - source_timestamps[0]).round() as i64
        }
        _ => source_video.offset_ms,
    };
    let timestamps = match vfr_timestamps(shown_timestamps, fps_num, fps_den, stem) {
        Some(ts) => {
            tracing::info!("[{stem}] variable frame rate: keeping the source timestamps");
            write_timestamps(&temp.timestamps_path, &ts, offset_ms)?;
            Some(temp.timestamps_path.as_path())
        }
        None if fps_divisor > 1 => {
            tracing::info!(
                "[{stem}] {fps:.3} fps: encoding at a 1/{fps_divisor} rate, the source timestamps keep the real one"
            );
            let first = shown_timestamps.first().copied().unwrap_or(0.0);
            let ts: Vec<f64> = shown_timestamps.iter().map(|t| t - first).collect();
            write_timestamps(&temp.timestamps_path, &ts, offset_ms)?;
            Some(temp.timestamps_path.as_path())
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
        sweep_probe_leftovers(&temp.path, stem);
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
        probe_source_byte_index(&video_file, ffms2_frames, stem)?
    } else {
        Vec::new()
    };

    let done = DoneFile::load_or_create(&temp.done_path)?;
    let (resumed, pending): (Vec<&SceneEntry>, Vec<&SceneEntry>) = scenes.iter().partition(|s| {
        let chunk_key = s.padded_index();
        done.is_done(&chunk_key, &temp.chunk_path(&chunk_key), s.frame_count())
    });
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
        source_rgb,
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

    let queue = Mutex::new(
        unmeasured
            .into_iter()
            .map(|s| (s, false))
            .chain(pending.into_iter().map(|s| (s, true))),
    );
    let first_err = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..num_workers {
            s.spawn(|| {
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
                fps: (fps_num, fps_den),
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

    tracing::info!("[{stem}] merging chunks");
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

    tracing::info!("[{stem}] processing audio");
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
    video_args.extend(source_video.display_args(out_w, out_h, video_info.orientation.roll));
    let video = MuxVideo {
        path: &video_only,
        args: video_args,
        timestamps,
        source_shift_ms: -source_video.matroska_start_ms,
        chapter_shift_ms: -source_video.chapter_start_ms,
        remove: true,
        expected_frames: Some(total_frames),
        tags,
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

/// Frames FFMS2 counts before the first one ffmpeg decodes, such as the open-GOP leftovers at
/// the start of a recording. The scene detector numbers its frames from after them.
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
    #[serde(default)]
    flags: String,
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
            "packet=pts_time,flags",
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
    stretched_transport_stream(ts, &times, frame_ms) || times_restart(&times, frame_ms)
}

/// FFMS_SEEK_LINEAR counts decoded frames, so one the decoder drops at the start shifts all later ones.
fn opens_on_undecodable_frames(packets: &[TsPacket]) -> bool {
    let Some(first) = packets.first() else {
        return false;
    };
    let Some(first_pts) = first.pts() else {
        return true;
    };
    !first.flags.starts_with('K')
        || packets
            .iter()
            .skip(1)
            .take(16)
            .any(|p| p.pts().is_some_and(|t| t < first_pts))
}

/// FFMS2 takes its time-jump threshold from an MPEG-TS's first two PTS, so a one-tick step makes every B-frame a jump.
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

/// H.264 and HEVC hold at most 16 frames for reordering.
fn times_restart(packet_times_s: &[f64], frame_ms: f64) -> bool {
    let reorder_s = 17.0 * frame_ms / 1000.0;
    let mut latest = f64::MIN;
    packet_times_s.iter().any(|&t| {
        let back = t < latest - reorder_s;
        latest = latest.max(t);
        back
    })
}

/// FFMS2 seeks by the index's key frames and times, which packed B-frames and repeated times make wrong.
fn reads_linearly(source: &SourceVideo, timestamps_ms: &[f64], packets: &[TsPacket]) -> bool {
    if source.codec == "mpeg4" && source.has_b_frames > 0 {
        return true;
    }
    // Matroska stores milliseconds, so a copy makes times this close equal.
    source.container == "mpegts"
        && !opens_on_undecodable_frames(packets)
        && timestamps_ms.windows(2).any(|w| (w[1] - w[0]).abs() < 1.0)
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

/// ffmpeg rebases audio to the container start; a stream starts at a leading frame in MPEG-TS, at the first shown in Matroska.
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
    Ok(((first_ms - start_s * 1000.0).round() as i64).max(0))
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
    source_shift_ms: i64,
    chapter_shift_ms: i64,
    /// Timecodes v2 file replacing the encode's constant frame rate.
    timestamps: Option<&'a Path>,
    /// Delete `path` after muxing; true only when it is avet's own temp file.
    remove: bool,
    /// Frames the finished file has to hold; None for `video = copy`.
    expected_frames: Option<u64>,
    /// None for `video = copy` and without `avet.provenance`.
    tags: Option<crate::provenance::Tags>,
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
    audio::extract(
        &job.source_file,
        &temp.tracks_path,
        audio_plan,
        &subtitles.extract,
    )?;
    let languages = audio::Languages::probe(&job.source_file, audio_plan.probe())?;

    let final_output = job.output_dir(&ctx.output_dir).join(format!("{stem}.mkv"));
    // An empty file is a leftover, not a result; the scanner ignores it for the same reason.
    match std::fs::metadata(&final_output) {
        Ok(m) if m.len() > 0 => bail!("output already exists: {}", final_output.display()),
        Ok(_) => tracing::warn!("[{stem}] replacing empty {}", final_output.display()),
        Err(_) => {}
    }

    // Into the temp dir first: the next scan reads a half-written output as "already done".
    tracing::info!("[{stem}] muxing to {}", final_output.display());
    // mkvmerge writes through an existing file, and a stopped publish leaves this name on the output.
    if let Err(e) = std::fs::remove_file(&temp.mux_path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e).with_context(|| format!("remove {}", temp.mux_path.display()));
    }
    let mut sources = audio::Sources::new(audio_plan, subtitles);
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
        video.timestamps,
        &temp.tracks_path,
        &languages.of_tracks(audio_plan, &subtitles.extract),
        &job.source_file,
        languages.video(),
        video.source_shift_ms,
        video.chapter_shift_ms,
        &sources,
        &temp.mux_path,
    )?;
    if video.expected_frames.is_none() {
        if !track_types(&temp.mux_path)?.iter().any(|t| t == "video") {
            encode::refuse_lost_video(&job.source_file)?;
        }
        realign_copied_video(&job.source_file, temp, stem, from_tracks.as_deref())?;
    }
    if let Err(e) = crate::mkv::trim_av1_codec_private(&temp.mux_path) {
        tracing::warn!(
            "[{stem}] could not remove frame metadata from the AV1 codec private data: {e:#}"
        );
    }

    if video.remove {
        let _ = std::fs::remove_file(video.path);
    }

    tracing::info!("[{stem}] validating output");
    encode::validate_output(&temp.mux_path, video.expected_frames)?;
    if video.expected_frames.is_none() {
        encode::validate_copied_video(&temp.mux_path, &job.source_file)?;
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
    tracing::info!(
        "[{stem}] done: {}",
        done_summary(
            source_bytes,
            output_bytes,
            started.elapsed().as_secs(),
            details
        )
    );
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

fn format_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb < 1024.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.2} GB", mb / 1024.0)
    }
}

fn format_duration(secs: u64) -> String {
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m{s:02}s"),
        (h, m, _) => format!("{h}h{m:02}m"),
    }
}

/// An index from another FFMS2 or FFmpeg build no longer opens; indexing again keeps the chunks.
fn open_indexed(video_file: &Path, index: &Path, stem: &str) -> Result<ffms2::VideoSource> {
    if index.exists() {
        tracing::info!("[{stem}] reusing existing index");
        match ffms2::VideoSource::open(video_file, index, ffms2::OpenOpts::default()) {
            Ok(vs) => return Ok(vs),
            Err(e) => {
                tracing::warn!("[{stem}] the existing index does not open - indexing again: {e:#}")
            }
        }
    }
    tracing::info!("[{stem}] indexing");
    ffms2::run_ffmsindex(video_file, index)?;
    tracing::info!("[{stem}] indexing done");
    ffms2::VideoSource::open(video_file, index, ffms2::OpenOpts::default())
}

/// FFMS2 puts the frames of AVI video with runs of B-frames out of order, having only decode
/// times to go by; with timestamps generated into a Matroska copy it does not.
fn frame_accurate_source(source: &Path, temp: &TempDir, stem: &str) -> Result<PathBuf> {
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
            "stream=has_b_frames:format=format_name",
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
    matroska_copy(source, temp)
}

fn matroska_copy(source: &Path, temp: &TempDir) -> Result<PathBuf> {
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
    .args(["-map", "0:v:0", "-c", "copy", "-f", "matroska"])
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
    let (Some(first), Some(actual)) = (first_video_pts(source)?, first_video_pts(&temp.mux_path)?)
    else {
        return Ok(());
    };
    // Can be negative: frames an MP4 edit list skips still play from the copied stream.
    let expected = first - source_start;
    let lead = (-expected).max(0.0);
    // mkvmerge drops what comes before a recording's first key frame; of MPEG-2 it drops some frames and retimes the rest.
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
        "[{stem}] moving the copied video by {video_ms} ms and the rest by {others_ms} ms"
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

/// The earliest time among the first packets; AVI gives presentation times to B-frames alone.
fn first_video_pts(path: &Path) -> Result<Option<f64>> {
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
    let earliest = |time: fn(&Packet) -> Option<&String>| {
        probe
            .packets
            .iter()
            .filter_map(|p| time(p)?.parse::<f64>().ok())
            .reduce(f64::min)
    };
    if probe.packets.iter().all(|p| p.pts_time.is_some()) {
        Ok(earliest(|p| p.pts_time.as_ref()))
    } else {
        Ok(earliest(|p| p.dts_time.as_ref()))
    }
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
    w.done.mark_done(&chunk_key, scene_frames, size_bytes)?;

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
    tracing::info!(
        "[{}] chunk {n_chunks}/{} - {pct}% - {enc_fps:.1} fps - {:.1} MB{eta}",
        w.stem,
        w.total_chunks,
        size_bytes as f64 / 1_048_576.0
    );
    Ok(())
}

fn measure_finished(w: &WorkerCtx, scene: &SceneEntry) -> Result<()> {
    let Some(ctx) = probe_context(w) else {
        return Ok(());
    };
    tracing::info!(
        "[{}] chunk {} already done, measuring it",
        w.stem,
        scene.padded_index()
    );
    let reference = target_quality::Reference::for_finished(&ctx, scene)?;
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
        source_rgb: w.source_rgb,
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
            "[{}] chunk {chunk_key} crf {} capped by max_encoded_percent, floor not held ({}, {:.0}% size)",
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
            if floor_held { "" } else { ", floor not held" },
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
                 in FFMS2 or the out-of-memory killer; the log before each stop shows how far it got."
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
    // Still loud - a typo in encode.toml has to be seen - but not a verdict on the file.
    if retried {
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
        tracing::error!("[{stem}] job failed - source kept, temp dir preserved\n{err:#}");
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

fn run_copy(
    job: &Job,
    ctx: &JobContext,
    config: &Config,
    stem: &str,
    temp: &TempDir,
    started: Instant,
) -> Result<()> {
    let ignored = ignored_video_opts(&config.avet);
    if !ignored.is_empty() {
        tracing::warn!("[{stem}] video = copy: ignoring {}", ignored.join(", "));
    }

    let audio_plan = audio::plan(&job.source_file, &config.audio, stem)?;
    for line in audio_plan.summary_lines() {
        tracing::info!("[{stem}] audio {line}");
    }
    audio::check_encoders(&job.source_file, &audio_plan)?;
    let subtitles = crate::subtitle::plan(
        &job.source_file,
        &config.subtitles,
        audio_plan.probe(),
        stem,
    )?;

    tracing::info!("[{stem}] copy video, processing audio");
    let source_video = probe_source_video(&job.source_file)?;
    let (source_shift_ms, chapter_shift_ms) = (
        -source_video.matroska_start_ms,
        -source_video.chapter_start_ms,
    );
    // mkvmerge times the B-frames of an AVI no better than FFMS2 orders them.
    let video_file = frame_accurate_source(&job.source_file, temp, stem)?;
    let video_tracks = if source_video.container == "mpegts" {
        first_program_video_tracks(&video_file, audio_plan.probe(), stem)?
    } else {
        None
    };
    let video = MuxVideo {
        path: &video_file,
        args: video_tracks.map_or_else(Vec::new, |ids| {
            let ids: Vec<String> = ids.iter().map(u64::to_string).collect();
            vec!["--video-tracks".to_string(), ids.join(",")]
        }),
        timestamps: None,
        source_shift_ms,
        chapter_shift_ms,
        remove: false,
        expected_frames: None,
        tags: None,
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

/// mkvmerge's IDs of the video tracks in the first video's program, when another program has video too.
fn first_program_video_tracks(
    source: &Path,
    options: &[&str],
    stem: &str,
) -> Result<Option<Vec<u64>>> {
    #[derive(serde::Deserialize)]
    struct Probe {
        #[serde(default)]
        programs: Vec<Program>,
        #[serde(default)]
        streams: Vec<Stream>,
    }
    #[derive(serde::Deserialize)]
    struct Program {
        #[serde(default)]
        streams: Vec<Member>,
    }
    #[derive(serde::Deserialize)]
    struct Member {
        index: usize,
    }
    #[derive(serde::Deserialize)]
    struct Stream {
        index: usize,
        #[serde(default)]
        codec_type: String,
        id: Option<String>,
    }

    let probe: Probe = match crate::ext::ffprobe_json(
        &[
            options,
            audio::STREAMS_ONLY,
            &[
                "-v",
                "error",
                "-show_entries",
                "program_stream=index:stream=index,codec_type,id",
                "-of",
                "json",
            ],
        ]
        .concat(),
        source,
    )
    .context("probe the programs")
    {
        Ok(probe) => probe,
        Err(e) if is_transient(&e) => return Err(e),
        Err(e) => {
            tracing::warn!("[{stem}] keeping the video of every program: {e:#}");
            return Ok(None);
        }
    };
    let videos: Vec<&Stream> = probe
        .streams
        .iter()
        .filter(|s| s.codec_type == "video")
        .collect();
    let Some(first) = videos.first() else {
        return Ok(None);
    };
    let own: Vec<usize> = probe
        .programs
        .iter()
        .filter(|p| p.streams.iter().any(|m| m.index == first.index))
        .flat_map(|p| p.streams.iter().map(|m| m.index))
        .collect();
    if own.is_empty() || videos.iter().all(|s| own.contains(&s.index)) {
        return Ok(None);
    }
    let tracks = crate::subtitle::identify(source, "video", options)?;
    let mut ids = Vec::new();
    for (n, video) in videos.iter().enumerate() {
        if !own.contains(&video.index) {
            continue;
        }
        match crate::subtitle::same_track(
            &tracks,
            |t| t.number,
            n,
            video.id.as_deref(),
            videos.len(),
        )[..]
        {
            [track] => ids.push(track.id),
            _ => return Ok(None),
        }
    }
    tracing::info!(
        "[{stem}] {} video track(s) of another program of the transport stream left out",
        videos.len() - ids.len()
    );
    Ok(Some(ids))
}

fn ignored_video_opts(a: &crate::config::AvetConfig) -> Vec<&'static str> {
    let mut v = Vec::new();
    if a.dv {
        v.push("dv");
    }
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
    v
}

/// Players and FFVship guess the colors of an untagged picture from its height, BT.709 above 650 lines.
fn untagged_hd_colors(
    hdr_args: &[String],
    not_yuv: bool,
    source_height: u32,
    output_height: u32,
) -> Vec<String> {
    let tagged = |flag: &str| hdr_args.iter().any(|a| a == flag);
    if not_yuv || source_height <= 650 || output_height > 650 || tagged("--matrix-coefficients") {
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
    crop_str: Option<&str>,
    target_height: Option<u32>,
    deinterlace: Option<crate::interlace::FieldOrder>,
    subsampling: PixelSubsampling,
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
        (Some(c), Some(_))
            if subsampling == PixelSubsampling::Yuv420 && c.y % 4 == 2 && c.h > 2 =>
        {
            Some(Crop {
                y: c.y + 2,
                h: c.h - 2,
                ..c
            })
        }
        (c, _) => c,
    };

    let (eff_w, eff_h) = match src_crop {
        Some(c) => (c.w, c.h),
        None => (src_w, src_h),
    };

    let scale_target: Option<(u32, u32)> = target_height.filter(|&th| eff_h > th).map(|th| {
        let th = round_down_even(th);
        let tw = (u64::from(eff_w) * u64::from(th) + u64::from(eff_h) / 2) / u64::from(eff_h);
        let tw = round_down_even(tw as u32);
        tracing::info!("[{stem}] auto-scale: {eff_w}x{eff_h} to {tw}x{th}");
        (tw, th)
    });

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

fn round_down_even(v: u32) -> u32 {
    v & !1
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
        mirror,
        fps_num,
        fps_den,
        target_bit_depth,
        dynamic_hdr,
        hdr10plus_frames,
        linear_decode,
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
    if let Some(mirror) = mirror {
        parts.push(format!("mirror={mirror:?}"));
    }
    if *linear_decode {
        parts.push("linear_decode".to_string());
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
    const PREFIXES: [&str; 4] = [
        "probe_",
        "cvvdp_",
        "cambi_",
        target_quality::Reference::PREFIX,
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
        tracing::info!("[{stem}] removed {removed} leftover probe file(s)");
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
    let mut announced = false;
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
                return Ok(true);
            }
        } else {
            unchanged = 0;
            if !announced {
                tracing::info!("[{stem}] file is still being written - waiting...");
                announced = true;
            }
            state = next;
        }

        // A copy that takes its time is no failure, and must not be made to wait like one.
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
    }
}

/// The pair that has to hold still for a copy to be done.
fn file_state(path: &Path) -> (u64, Option<std::time::SystemTime>) {
    match std::fs::metadata(path) {
        Ok(m) => (m.len(), m.modified().ok()),
        Err(_) => (0, None),
    }
}

/// Cumulative source bytes by frame; empty when it cannot be trusted, which disables the
/// size cap for the whole job rather than silently for its tail.
fn probe_source_byte_index(source: &Path, frames: u64, stem: &str) -> Result<Vec<u64>> {
    let parsed: Packets = match crate::ext::ffprobe_json_with_timeout(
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
    ) {
        Ok(p) => p,
        Err(e) if is_transient(&e) => return Err(e).context("probe the source's packet sizes"),
        Err(e) => {
            tracing::warn!("[{stem}] source packet-size probe failed: {e:#} - size cap disabled");
            return Ok(Vec::new());
        }
    };

    // An edit list marks the packets it hides with ffprobe's D flag.
    let shown: Vec<Pkt> = parsed
        .packets
        .into_iter()
        .filter(|p| !p.flags.contains('D'))
        .collect();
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

#[derive(serde::Deserialize)]
struct Packets {
    #[serde(default)]
    packets: Vec<Pkt>,
}
#[derive(serde::Deserialize)]
struct Pkt {
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    pts: Option<i64>,
    #[serde(default)]
    flags: String,
}

fn cumulative_packet_bytes(packets: &[Pkt]) -> Option<Vec<u64>> {
    let timestamped = packets.iter().filter(|p| p.pts.is_some()).count();
    if timestamped != 0 && timestamped * 2 <= packets.len() {
        return None;
    }

    let size = |pk: &Pkt| {
        pk.size
            .as_deref()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let mut sorted: Vec<(i64, u64)> = packets
        .iter()
        .filter_map(|pk| Some((pk.pts?, size(pk))))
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
            size(pk)
        };
        cum.push(acc);
    }
    Some(cum)
}

/// Rebased to 0, or None while every frame is within half a frame of the encoder's rate.
fn vfr_timestamps(ts: &[f64], fps_num: u32, fps_den: u32, stem: &str) -> Option<Vec<f64>> {
    let first = *ts.first()?;
    let frame_ms = 1000.0 * fps_den as f64 / fps_num as f64;
    let rebased: Vec<f64> = ts.iter().map(|t| t - first).collect();

    let constant = rebased
        .iter()
        .enumerate()
        .all(|(i, t)| (t - i as f64 * frame_ms).abs() <= frame_ms / 2.0);
    if constant {
        return None;
    }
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
    /// First frame after the container start, which ffmpeg rebases the audio to.
    offset_ms: i64,
    /// mkvmerge reads a Matroska source's own tracks and chapters without that rebase.
    matroska_start_ms: i64,
    chapter_start_ms: i64,
    sar: Option<(u32, u32)>,
    /// Matroska PixelCrop or MP4 `clap` as left, top, right, bottom.
    container_crop: [u32; 4],
    container: String,
    codec: String,
    has_b_frames: u32,
}

impl SourceVideo {
    /// The picture a player shows, in FFMS2's frame: ffmpeg applies a container crop, FFMS2 does not.
    fn visible(&self, width: u32, height: u32) -> Crop {
        let [left, top, right, bottom] = self.container_crop;
        if self.container_crop == [0; 4] {
            return Crop {
                w: width,
                h: height,
                x: 0,
                y: 0,
            };
        }
        let w = width
            .checked_sub(left.saturating_add(right))
            .filter(|&w| w > 0);
        let h = height
            .checked_sub(top.saturating_add(bottom))
            .filter(|&h| h > 0);
        // What a container hides is no picture, an odd edge included.
        let (x, y) = ((left + 1) & !1, (top + 1) & !1);
        match (w, h) {
            (Some(w), Some(h)) if left + w > x + 1 && top + h > y + 1 => Crop {
                w: (left + w - x) & !1,
                h: (top + h - y) & !1,
                x,
                y,
            },
            _ => Crop {
                w: width,
                h: height,
                x: 0,
                y: 0,
            },
        }
    }

    /// `roll` in degrees counter-clockwise, as Matroska's ProjectionPoseRoll.
    fn display_args(&self, width: u32, height: u32, roll: i64) -> Vec<String> {
        let mut args = Vec::new();
        if let Some((n, d)) = self.sar.filter(|&(n, d)| n > 0 && d > 0 && n != d) {
            let display_width = (u64::from(width) * u64::from(n) + u64::from(d) / 2) / u64::from(d);
            args.extend([
                "--display-dimensions".into(),
                format!("0:{display_width}x{height}"),
            ]);
        }
        if roll != 0 {
            args.extend(["--projection-pose-roll".into(), format!("0:{roll}")]);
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
    #[serde(default)]
    has_b_frames: u32,
    avg_frame_rate: String,
    #[serde(default)]
    r_frame_rate: String,
    start_time: Option<String>,
    sample_aspect_ratio: Option<String>,
    #[serde(default)]
    side_data_list: Vec<VideoProbeSideData>,
}
#[derive(serde::Deserialize)]
struct VideoProbeSideData {
    crop_top: Option<u32>,
    crop_bottom: Option<u32>,
    crop_left: Option<u32>,
    crop_right: Option<u32>,
}
#[derive(serde::Deserialize, Default)]
struct VideoProbeFormat {
    #[serde(default)]
    format_name: String,
    start_time: Option<String>,
}

fn probe_source_video(source: &Path) -> Result<SourceVideo> {
    let probe: VideoProbe = crate::ext::ffprobe_json(
        &["-v", "error", "-select_streams", "v:0",
          "-show_entries", "stream=codec_name,has_b_frames,avg_frame_rate,r_frame_rate,start_time,sample_aspect_ratio",
          "-show_entries", "stream_side_data=crop_top,crop_bottom,crop_left,crop_right",
          "-show_entries", "format=format_name,start_time",
          "-of", "json"],
        source,
    )
    .context("probe the source video stream")?;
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
        // MPEG-TS; r_frame_rate is the container's own rate and still there.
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
        let container_crop = stream
            .side_data_list
            .iter()
            .find(|s| s.crop_top.is_some())
            .map_or([0; 4], |s| {
                [s.crop_left, s.crop_top, s.crop_right, s.crop_bottom].map(|e| e.unwrap_or(0))
            });

        Ok(SourceVideo {
            fps_num,
            fps_den,
            offset_ms: (video_start - container_start).max(0),
            matroska_start_ms: if matroska { container_start } else { 0 },
            chapter_start_ms: if matroska {
                container_start
            } else {
                container_start.max(0)
            },
            sar,
            container_crop,
            container: probe.format.format_name,
            codec: stream.codec_name,
            has_b_frames: stream.has_b_frames,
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
mod tests {
    use super::*;
    use crate::config::SceneDetectionConfig;

    fn opts() -> EncodeOptions {
        EncodeOptions {
            fps_num: 24,
            fps_den: 1,
            ..Default::default()
        }
    }

    #[test]
    fn fingerprint_changes_with_profile() {
        use crate::config::Encoder;
        let args = vec!["--crf".to_string(), "28".to_string()];
        let sc = SceneDetectionConfig::default();
        let enc = Some(Encoder::SvtAv1);
        let base = profile_fingerprint(enc, &args, &opts(), &sc, None);

        assert_eq!(base, profile_fingerprint(enc, &args, &opts(), &sc, None));

        // Resuming across a switch would merge one binary's chunks into the other's.
        assert_ne!(
            base,
            profile_fingerprint(Some(Encoder::SvtAv1Hdr), &args, &opts(), &sc, None)
        );

        let args2 = vec!["--crf".to_string(), "30".to_string()];
        assert_ne!(base, profile_fingerprint(enc, &args2, &opts(), &sc, None));

        let mut o = opts();
        o.scale = Some((1920, 1080));
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let tq = crate::config::TargetQualityConfig {
            jod: 9.6,
            ..Default::default()
        };
        assert_ne!(
            base,
            profile_fingerprint(enc, &args, &opts(), &sc, Some(&tq))
        );

        let mut o = opts();
        o.dynamic_hdr = DynamicHdr {
            hdr10plus: true,
            dolby_vision: false,
        };
        let hdr10plus = profile_fingerprint(enc, &args, &o, &sc, None);
        assert_ne!(base, hdr10plus);
        o.dynamic_hdr.dolby_vision = true;
        assert_ne!(hdr10plus, profile_fingerprint(enc, &args, &o, &sc, None));

        // Falling back to the decoder's values must not resume onto bitstream chunks.
        let mut o = opts();
        o.dynamic_hdr = DynamicHdr {
            hdr10plus: true,
            dolby_vision: false,
        };
        o.hdr10plus_frames = Some(crate::hevc::Hdr10PlusFrames::default());
        assert_ne!(hdr10plus, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.fps_den = 2;
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.mirror = Some(crate::ffms2::Mirror::Horizontal);
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.linear_decode = true;
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.crop = Some(Crop {
            w: 1920,
            h: 800,
            x: 0,
            y: 140,
        });
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.target_bit_depth = Some(10);
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

        let mut o = opts();
        o.deinterlace = Some(crate::interlace::FieldOrder::Tff);
        assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));
    }

    #[test]
    fn the_lp_avet_adds_on_a_single_cpu_leaves_the_fingerprint_as_it_was() {
        let strings = |args: &[&str]| args.iter().map(ToString::to_string).collect::<Vec<_>>();
        let on_one_cpu = strings(&["--crf", "28", "--lp", "1"]);

        let config = Config::from_str_for_test("encoder = \"svt-av1\"\n").unwrap();
        assert_eq!(
            fingerprint_args(&config, &on_one_cpu),
            strings(&["--crf", "28"])
        );

        let config =
            Config::from_str_for_test("encoder = \"svt-av1\"\n[encoder_params]\nlp = 1\n").unwrap();
        assert_eq!(fingerprint_args(&config, &on_one_cpu), on_one_cpu);
    }

    #[test]
    fn the_encoder_rate_is_a_reduced_fraction() {
        assert_eq!(reduced_rate(300, 2), (150, 1));
        assert_eq!(reduced_rate(1000, 4), (250, 1));
        assert_eq!(reduced_rate(240_000, 2002), (120_000, 1001));
        assert_eq!(reduced_rate(24_000, 1001), (24_000, 1001));
        assert_eq!(reduced_rate(25, 1), (25, 1));
    }

    #[test]
    fn a_changed_profile_discards_scenes_chunks_and_target_quality_results() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp = TempDir::for_video(dir.path(), "film");
        temp.create_dirs().unwrap();
        invalidate_stale_cache(&temp, "old", "t").unwrap();
        let chunk = temp.chunks_dir.join("00001.ivf");
        for path in [&temp.scenes_path, &temp.done_path, &temp.tq_path, &chunk] {
            std::fs::write(path, "x").unwrap();
        }

        invalidate_stale_cache(&temp, "old", "t").unwrap();
        assert!(temp.tq_path.exists());
        assert!(chunk.exists());

        invalidate_stale_cache(&temp, "new", "t").unwrap();
        for path in [&temp.scenes_path, &temp.done_path, &temp.tq_path, &chunk] {
            assert!(!path.exists(), "{} survived", path.display());
        }
    }

    #[test]
    fn a_key_at_its_default_leaves_the_fingerprint_as_it_was() {
        // What a release adding a key looks like to a job already in flight.
        assert_eq!(changed_fields(&SceneDetectionConfig::default()), "");
        let sc = SceneDetectionConfig {
            min_scene_len: 12,
            speed: crate::config::SceneDetectionSpeedConfig::Fast,
            ..Default::default()
        };
        assert_eq!(changed_fields(&sc), r#"min_scene_len=12,speed="fast""#);

        let tq = crate::config::TargetQualityConfig {
            jod: 9.6,
            max_cambi: Some(5.0),
            ..Default::default()
        };
        assert_eq!(changed_fields(&tq), "jod=9.6,max_cambi=5.0");
    }
}

#[cfg(test)]
mod failure_class_tests {
    use super::*;

    #[test]
    fn transient_survives_both_construction_orders() {
        // As a context on a real error, which is how a bad profile is reported.
        let as_context = Err::<(), _>(anyhow::anyhow!("parse encode.toml"))
            .context(Transient)
            .unwrap_err();
        assert!(is_transient(&as_context));

        // As the base error, which is how wait_for_stable reports an unfinished copy.
        let as_base = anyhow::Error::new(Transient).context("file is empty or missing");
        assert!(is_transient(&as_base));

        let wrapped = Err::<(), _>(as_base).context("run job").unwrap_err();
        assert!(is_transient(&wrapped));
    }

    #[test]
    fn a_rejected_profile_is_transient_through_the_real_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let toml = dir.path().join("encode.toml");
        std::fs::write(&toml, "encoder = \"svt-av1\"\n[avet]\nscale = 0\n").unwrap();

        let ctx = JobContext {
            input_dir: dir.path().to_path_buf(),
            output_dir: dir.path().join("output"),
            poll: std::time::Duration::from_secs(60),
        };
        let job = Job {
            encode_toml: toml,
            source_file: dir.path().join("film.mkv"),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let err = run(&job, &ctx).unwrap_err();
        assert!(format!("{err:#}").contains("avet.scale"), "got: {err:#}");
        assert!(is_transient(&err), "got: {err:#}");
    }

    #[test]
    fn a_timeout_and_a_full_disk_are_transient_but_an_encoder_failure_is_not() {
        let timeout = anyhow::Error::new(Transient).context("ffprobe did not finish within 120s");
        assert!(is_transient(&timeout.context("HDR detection")));

        let disk_full = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::StorageFull))
            .context("write chunk");
        assert!(is_transient(&disk_full));

        let real = anyhow::anyhow!("encoder exited with status 1");
        assert!(!is_transient(&real.context("encode chunk 3")));
    }

    #[test]
    fn the_retry_log_leaves_the_transient_marker_out() {
        let config = anyhow::anyhow!("unknown field `corp`")
            .context("parse encode.toml")
            .context(Transient);
        assert_eq!(reason(&config), "parse encode.toml: unknown field `corp`");
        let copy = anyhow::Error::new(Transient).context("file is empty or missing");
        assert_eq!(reason(&copy), "file is empty or missing");
    }

    #[test]
    fn a_tool_that_does_not_start_and_a_share_that_went_away_are_retried() {
        let missing = crate::ext::spawn(
            &mut std::process::Command::new("/nonexistent/SvtAv1EncApp"),
            "encoder",
        )
        .unwrap_err();
        assert!(is_transient(&missing), "got: {missing:#}");

        let stale = anyhow::Error::new(std::io::Error::from(
            std::io::ErrorKind::StaleNetworkFileHandle,
        ))
        .context("read done.json");
        assert!(is_transient(&stale), "got: {stale:#}");
        let denied = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            .context("read done.json");
        assert!(!is_transient(&denied), "got: {denied:#}");
    }

    fn counted(temp: &TempDir) -> Option<String> {
        std::fs::read_to_string(&temp.attempts_path).ok()
    }

    #[test]
    fn three_starts_in_a_row_that_never_returned_lock_the_file_out() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp = TempDir::for_video(dir.path(), "film");
        temp.create_dirs().unwrap();
        let attempts = Attempts::new();

        // A job that returns, with an error or without, breaks the row.
        std::mem::forget(attempts.start(&temp).unwrap());
        drop(attempts.start(&temp).unwrap());
        assert_eq!(counted(&temp), None);

        for _ in 0..3 {
            std::mem::forget(attempts.start(&temp).unwrap());
        }
        assert_eq!(counted(&temp).as_deref(), Some("3"));
        let Err(err) = attempts.start(&temp) else {
            panic!("a fourth start was let through")
        };
        assert!(
            format!("{err:#}").contains("stopped 3 times in a row"),
            "got: {err:#}"
        );
        assert!(!is_transient(&err), "got: {err:#}");

        // Once the user deletes .failed, the file starts over.
        std::mem::forget(attempts.start(&temp).unwrap());
        assert_eq!(counted(&temp).as_deref(), Some("1"));
    }

    #[test]
    fn a_stop_avet_was_told_about_is_no_crash() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp = TempDir::for_video(dir.path(), "film");
        temp.create_dirs().unwrap();
        let attempts = Attempts::new();

        std::mem::forget(attempts.start(&temp).unwrap());
        let running = attempts.start(&temp).unwrap();
        assert_eq!(counted(&temp).as_deref(), Some("2"));

        // SIGTERM, then docker stop's SIGKILL once its timeout is up.
        attempts.stop_requested();
        std::mem::forget(running);
        assert_eq!(counted(&temp).as_deref(), Some("1"));

        // A job that begins after the signal is not counted either.
        std::mem::forget(attempts.start(&temp).unwrap());
        assert_eq!(counted(&temp).as_deref(), Some("1"));
    }

    #[test]
    fn a_tool_killed_three_times_in_a_row_locks_the_file_out() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp = TempDir::for_video(dir.path(), "film");
        temp.create_dirs().unwrap();
        let attempts = Attempts::new();
        let killed = |attempts: &Attempts| {
            let mut attempt = attempts.start(&temp).unwrap();
            attempt.counts = true;
        };

        killed(&attempts);
        killed(&attempts);
        assert_eq!(counted(&temp).as_deref(), Some("2"));
        drop(attempts.start(&temp).unwrap());
        assert_eq!(counted(&temp), None);

        for _ in 0..3 {
            killed(&attempts);
        }
        let Err(err) = attempts.start(&temp) else {
            panic!("a fourth start was let through")
        };
        assert!(
            format!("{err:#}").contains("stopped 3 times in a row"),
            "got: {err:#}"
        );
        assert!(!is_transient(&err), "got: {err:#}");

        let attempts = Attempts::new();
        let mut attempt = attempts.start(&temp).unwrap();
        attempts.stop_requested();
        attempt.counts = true;
        drop(attempt);
        assert_eq!(counted(&temp), None);
    }

    #[test]
    fn a_failure_that_keeps_coming_back_is_tried_at_growing_intervals() {
        use std::time::Duration;
        let dir = tempfile::TempDir::new().unwrap();
        let toml = dir.path().join("encode.toml");
        std::fs::write(&toml, "encoder = \"svt-av1\"\n").unwrap();
        let job = Job {
            encode_toml: toml.clone(),
            source_file: dir.path().join("film.mkv"),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let retries = Retries(Mutex::new(std::collections::BTreeMap::new()));
        let (poll, start) = (Duration::from_secs(60), Instant::now());
        let profile = crate::resume::profile_id(&toml);

        assert!(retries.due_at(&job, start));
        let waits: Vec<u64> = (0..9)
            .map(|_| {
                retries
                    .failed(&job, profile.as_deref(), poll, start)
                    .as_secs()
                    / 60
            })
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert!(!retries.due_at(&job, start + Duration::from_secs(59 * 60)));
        assert!(retries.due_at(&job, start + Duration::from_secs(60 * 60)));

        std::fs::write(&toml, "encoder = \"svt-av1-hdr\"\n").unwrap();
        assert!(retries.due_at(&job, start));
        let fixed = crate::resume::profile_id(&toml);
        assert_eq!(retries.failed(&job, fixed.as_deref(), poll, start), poll);

        retries.clear(&job);
        assert!(retries.due_at(&job, start));
    }

    #[test]
    fn an_ordinary_failure_is_not_transient() {
        let err = Err::<(), _>(anyhow::anyhow!("encoder failed"))
            .context("chunk 00007")
            .unwrap_err();
        assert!(!is_transient(&err));
    }
}

#[cfg(test)]
mod output_param_tests {
    use super::*;

    fn packets(json: &str) -> Vec<Pkt> {
        serde_json::from_str::<Packets>(json).unwrap().packets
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
    fn the_done_line_gives_both_sizes_the_share_and_the_time() {
        let details = ["encoded at 14.3 fps".to_string()];
        assert_eq!(
            done_summary(4_521_000_000, 1_210_000_000, 11_532, &details),
            "4.21 GB to 1.13 GB (27% of the source) in 3h12m, encoded at 14.3 fps"
        );
        assert_eq!(
            done_summary(150_000, 420_000, 7, &[]),
            "0.1 MB to 0.4 MB (280% of the source) in 7s"
        );
        assert_eq!(
            done_summary(0, 420_000, 725, &[]),
            "0.0 MB to 0.4 MB in 12m05s"
        );
        assert_eq!(
            [
                format_duration(0),
                format_duration(3600),
                format_duration(86_399)
            ],
            ["0s", "1h00m", "23h59m"]
        );
    }

    #[test]
    fn the_tq_summary_spans_every_chunk_and_names_the_lowest_score() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("tq.json");
        // Chunk 2 was solved before tq.json kept the score.
        std::fs::write(&path, r#"{"00002": 38.0}"#).unwrap();
        let cache = CrfCache::load_or_create(&path).unwrap();
        cache.insert("00001", 24.25, 9.61).unwrap();
        cache.insert("00003", 31.0, 9.512).unwrap();
        cache.insert("00009", 70.0, 9.9).unwrap();

        let scenes = [scene(0, 0, 23), scene(1, 24, 47), scene(2, 48, 71)];
        assert_eq!(
            tq_summary(&cache, &scenes).as_deref(),
            Some("crf 24.25-38 (median 31), lowest JOD 9.512")
        );
        assert_eq!(
            tq_summary(&cache, &scenes[..1]).as_deref(),
            Some("crf 24.25, lowest JOD 9.610")
        );
        assert_eq!(tq_summary(&cache, &[scene(3, 72, 95)]), None);
    }

    #[test]
    fn crop_is_normalized_before_anything_downstream_sees_it() {
        // Unrounded, the metric tool and the encoder compared frames a line apart.
        let (scale, crop, vf) = compute_output_params(
            1920,
            1080,
            Some("crop=1920:801:0:141"),
            None,
            None,
            PixelSubsampling::Yuv420,
            "t",
        );
        let crop = crop.expect("crop should survive normalization");
        assert_eq!((crop.w, crop.h, crop.x, crop.y), (1920, 800, 0, 140));
        assert_eq!(vf.as_deref(), Some("crop=1920:800:0:140"));
        assert_eq!(scale, None);
    }

    fn source_video(json: &str) -> SourceVideo {
        SourceVideo::from_probe(serde_json::from_str(json).unwrap()).unwrap()
    }

    #[test]
    fn b_frame_reordering_is_no_restart_and_a_join_back_in_time_is() {
        let frame_ms = 1000.0 / 24.0;
        let f = frame_ms / 1000.0;
        assert!(!times_restart(
            &[0.0, 3.0 * f, f, 2.0 * f, 6.0 * f, 4.0 * f, 5.0 * f],
            frame_ms
        ));
        assert!(!times_restart(
            &[0.0, 16.0 * f, f, 2.0 * f, 3.0 * f],
            frame_ms
        ));
        assert!(!times_restart(&[], frame_ms));
        assert!(times_restart(&[8.0, 8.04, 8.08, 1.4, 1.44], frame_ms));
    }

    #[test]
    fn only_mpeg4_with_b_frames_and_transport_streams_with_repeated_times_decode_linearly() {
        let source = |container: &str, codec: &str, b_frames: u32| {
            source_video(&format!(
                r#"{{"streams": [{{"avg_frame_rate": "24/1", "codec_name": "{codec}", "has_b_frames": {b_frames}}}],
            "format": {{"format_name": "{container}"}}}}"#
            ))
        };
        let distinct = [0.0, 41.7, 83.3, 125.0];
        let repeated = [0.0, 41.7, 8333.3, 8333.33, 8375.0];
        let clean = ts_packets(&[("0.0", "K__"), ("0.125", "___"), ("0.042", "___")]);

        assert!(reads_linearly(&source("avi", "mpeg4", 1), &distinct, &[]));
        assert!(reads_linearly(
            &source("matroska,webm", "mpeg4", 1),
            &distinct,
            &[]
        ));
        assert!(reads_linearly(
            &source("mov,mp4,m4a,3gp,3g2,mj2", "mpeg4", 1),
            &distinct,
            &[]
        ));
        assert!(!reads_linearly(&source("avi", "mpeg4", 0), &distinct, &[]));
        assert!(!reads_linearly(
            &source("matroska,webm", "mpeg4", 0),
            &distinct,
            &[]
        ));
        assert!(!reads_linearly(&source("avi", "h264", 2), &distinct, &[]));
        assert!(reads_linearly(
            &source("mpegts", "h264", 2),
            &repeated,
            &clean
        ));
        assert!(!reads_linearly(
            &source("mpegts", "h264", 2),
            &distinct,
            &clean
        ));
        assert!(!reads_linearly(
            &source("matroska,webm", "h264", 2),
            &repeated,
            &[]
        ));
    }

    fn ts_packets(packets: &[(&str, &str)]) -> Vec<TsPacket> {
        packets
            .iter()
            .map(|(pts, flags)| TsPacket {
                pts_time: Some(pts.to_string()),
                flags: flags.to_string(),
            })
            .collect()
    }

    #[test]
    fn a_transport_stream_opening_on_frames_the_decoder_drops_is_not_read_linearly() {
        let source = source_video(
            r#"{"streams": [{"avg_frame_rate": "24/1", "codec_name": "h264", "has_b_frames": 2}],
            "format": {"format_name": "mpegts"}}"#,
        );
        let repeated = [0.0, 41.7, 8333.3, 8333.33, 8375.0];

        let leading = ts_packets(&[("2.0", "K__"), ("1.958", "___"), ("2.125", "___")]);
        assert!(!reads_linearly(&source, &repeated, &leading));
        let mid_gop = ts_packets(&[("2.0", "___"), ("2.042", "K__"), ("2.083", "___")]);
        assert!(!reads_linearly(&source, &repeated, &mid_gop));
        let no_time = vec![TsPacket {
            pts_time: None,
            flags: "K__".to_string(),
        }];
        assert!(!reads_linearly(&source, &repeated, &no_time));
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
    fn aspect_and_rotation_become_mkvmerge_options() {
        let anamorphic = source_video(
            r#"{"streams": [{"avg_frame_rate": "25/1", "sample_aspect_ratio": "64:45"}]}"#,
        );
        assert_eq!(
            anamorphic.display_args(720, 576, 0),
            ["--display-dimensions", "0:1024x576"]
        );
        assert_eq!(
            anamorphic.display_args(360, 288, 0),
            ["--display-dimensions", "0:512x288"]
        );

        let square = source_video(
            r#"{"streams": [{"avg_frame_rate": "25/1", "sample_aspect_ratio": "1:1"}]}"#,
        );
        assert!(square.display_args(1920, 1080, 0).is_empty());
        let unknown = source_video(
            r#"{"streams": [{"avg_frame_rate": "25/1", "sample_aspect_ratio": "0:1"}]}"#,
        );
        assert!(unknown.display_args(1920, 1080, 0).is_empty());

        assert_eq!(
            square.display_args(640, 360, -90),
            ["--projection-pose-roll", "0:-90"]
        );
    }

    #[test]
    fn a_container_crop_is_the_picture_in_ffms2s_frame() {
        let cropped = source_video(
            r#"{"streams": [{"avg_frame_rate": "24/1", "side_data_list": [
            {"side_data_type": "Frame Cropping", "crop_top": 8, "crop_bottom": 12, "crop_left": 0, "crop_right": 2}]}]}"#,
        );
        assert_eq!(
            cropped.visible(640, 296),
            Crop {
                w: 638,
                h: 276,
                x: 0,
                y: 8
            }
        );
        assert_eq!(
            cropped.visible(10, 10),
            Crop {
                w: 10,
                h: 10,
                x: 0,
                y: 0
            }
        );

        let odd = source_video(
            r#"{"streams": [{"avg_frame_rate": "24/1", "side_data_list": [
            {"side_data_type": "Frame Cropping", "crop_top": 7, "crop_bottom": 76, "crop_left": 3, "crop_right": 0}]}]}"#,
        );
        assert_eq!(
            odd.visible(640, 360),
            Crop {
                w: 636,
                h: 276,
                x: 4,
                y: 8
            }
        );

        let plain = source_video(
            r#"{"streams": [{"avg_frame_rate": "24/1", "side_data_list": [{"rotation": 90}]}]}"#,
        );
        assert_eq!(
            plain.visible(640, 360),
            Crop {
                w: 640,
                h: 360,
                x: 0,
                y: 0
            }
        );
        assert_eq!(
            plain.visible(321, 181),
            Crop {
                w: 321,
                h: 181,
                x: 0,
                y: 0
            }
        );

        let sliver = source_video(
            r#"{"streams": [{"avg_frame_rate": "24/1", "side_data_list": [
            {"side_data_type": "Frame Cropping", "crop_top": 0, "crop_bottom": 0, "crop_left": 3, "crop_right": 6}]}]}"#,
        );
        assert_eq!(
            sliver.visible(10, 10),
            Crop {
                w: 10,
                h: 10,
                x: 0,
                y: 0
            }
        );
    }

    #[test]
    fn an_untagged_hd_source_brought_below_651_lines_is_tagged_as_bt709() {
        let all = [
            "--color-primaries",
            "1",
            "--transfer-characteristics",
            "1",
            "--matrix-coefficients",
            "1",
        ];
        assert_eq!(untagged_hd_colors(&[], false, 720, 536), all);
        assert_eq!(untagged_hd_colors(&[], false, 1080, 480), all);
        assert!(untagged_hd_colors(&[], false, 1080, 800).is_empty());
        assert!(untagged_hd_colors(&[], false, 576, 432).is_empty());
        assert_eq!(untagged_hd_colors(&[], false, 651, 650), all);
        assert!(untagged_hd_colors(&[], false, 650, 480).is_empty());
        assert!(untagged_hd_colors(&[], false, 1080, 651).is_empty());
        assert!(untagged_hd_colors(&[], true, 1080, 480).is_empty());
        let matrix = ["--matrix-coefficients".to_string(), "5".to_string()];
        assert!(untagged_hd_colors(&matrix, false, 1080, 480).is_empty());
        let primaries = ["--color-primaries".to_string(), "9".to_string()];
        assert_eq!(untagged_hd_colors(&primaries, false, 1080, 480), all[2..]);
    }

    #[test]
    fn an_odd_frame_size_loses_its_last_column_and_row_up_front() {
        let (scale, crop, vf) =
            compute_output_params(321, 181, None, None, None, PixelSubsampling::Yuv420, "t");
        assert_eq!(
            crop,
            Some(Crop {
                w: 320,
                h: 180,
                x: 0,
                y: 0
            })
        );
        assert_eq!(vf.as_deref(), Some("crop=320:180:0:0"));
        assert_eq!(scale, None);

        assert_eq!(
            compute_output_params(320, 180, None, None, None, PixelSubsampling::Yuv420, "t").1,
            None
        );
    }

    #[test]
    fn crop_larger_than_the_source_is_dropped() {
        let (_, crop, vf) = compute_output_params(
            1280,
            720,
            Some("crop=1920:800:0:140"),
            None,
            None,
            PixelSubsampling::Yuv420,
            "t",
        );
        assert_eq!(crop, None);
        assert_eq!(vf, None);
    }

    #[test]
    fn scale_applies_to_the_cropped_size_and_keeps_even_edges() {
        let (scale, crop, vf) = compute_output_params(
            1920,
            1080,
            Some("crop=1920:800:0:140"),
            Some(400),
            None,
            PixelSubsampling::Yuv420,
            "t",
        );
        assert_eq!(crop.map(|c| (c.w, c.h)), Some((1920, 800)));
        assert_eq!(scale, Some((960, 400)));
        assert_eq!(vf.as_deref(), Some("crop=1920:800:0:140,scale=960:400"));

        let tff = Some(crate::interlace::FieldOrder::Tff);
        let (_, _, vf) = compute_output_params(
            720,
            576,
            Some("crop=704:576:8:0"),
            Some(288),
            tff,
            PixelSubsampling::Yuv420,
            "t",
        );
        assert_eq!(
            vf.as_deref(),
            Some("crop=704:576:8:0,bwdif=mode=send_frame:parity=tff:deint=all,scale=352:288")
        );
    }

    #[test]
    fn an_interlaced_crop_starts_on_the_next_whole_pair_of_chroma_rows_inside_it() {
        let tff = Some(crate::interlace::FieldOrder::Tff);
        let crop = |y, h, deinterlace| {
            compute_output_params(
                720,
                576,
                Some(&format!("crop=720:{h}:0:{y}")),
                None,
                deinterlace,
                PixelSubsampling::Yuv420,
                "t",
            )
            .1
            .map(|c| (c.y, c.h))
        };
        assert_eq!(crop(70, 436, tff), Some((72, 434)));
        assert_eq!(crop(72, 432, tff), Some((72, 432)));
        assert_eq!(crop(70, 436, None), Some((70, 436)));
        assert_eq!(crop(2, 572, tff), Some((4, 570)));
    }

    #[test]
    fn an_interlaced_crop_without_vertically_subsampled_chroma_keeps_its_rows() {
        let tff = Some(crate::interlace::FieldOrder::Tff);
        for subsampling in [PixelSubsampling::Yuv422, PixelSubsampling::Yuv444] {
            let crop = compute_output_params(
                320,
                240,
                Some("crop=320:204:0:18"),
                None,
                tff,
                subsampling,
                "t",
            )
            .1
            .map(|c| (c.y, c.h));
            assert_eq!(crop, Some((18, 204)), "{subsampling:?}");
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
    fn scale_above_the_source_height_is_not_an_upscale() {
        let (scale, _, vf) = compute_output_params(
            1280,
            720,
            None,
            Some(1080),
            None,
            PixelSubsampling::Yuv420,
            "t",
        );
        assert_eq!(scale, None);
        assert_eq!(vf, None);
    }

    #[test]
    fn a_scale_reaches_the_target_height_exactly() {
        assert_eq!(
            compute_output_params(
                3840,
                2140,
                None,
                Some(1080),
                None,
                PixelSubsampling::Yuv420,
                "t"
            )
            .0,
            Some((1938, 1080))
        );
        assert_eq!(
            compute_output_params(
                1920,
                804,
                None,
                Some(480),
                None,
                PixelSubsampling::Yuv420,
                "t"
            )
            .0,
            Some((1146, 480))
        );
        assert_eq!(
            compute_output_params(
                320,
                138,
                None,
                Some(88),
                None,
                PixelSubsampling::Yuv420,
                "t"
            )
            .0,
            Some((204, 88))
        );
        assert_eq!(
            compute_output_params(
                1920,
                1080,
                None,
                Some(721),
                None,
                PixelSubsampling::Yuv420,
                "t"
            )
            .0,
            Some((1280, 720))
        );
        for h in (66..=4320).step_by(2) {
            assert_eq!(
                compute_output_params(3840, h, None, Some(64), None, PixelSubsampling::Yuv420, "t")
                    .0
                    .map(|s| s.1),
                Some(64),
                "height {h}"
            );
        }
    }

    fn scene(index: usize, start: u64, end: u64) -> SceneEntry {
        SceneEntry {
            index,
            start_frame: start,
            end_frame: end,
        }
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
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    const POLL: std::time::Duration = std::time::Duration::from_secs(60);

    #[test]
    fn archiving_never_overwrites_an_earlier_source() {
        let dir = tempfile::TempDir::new().unwrap();
        let first = dir.path().join("Episode 01.mkv");

        assert_eq!(free_path(&first).unwrap(), first);

        std::fs::write(&first, b"season 1").unwrap();
        let second = free_path(&first).unwrap();
        assert_eq!(second, dir.path().join("Episode 01.2.mkv"));

        std::fs::write(&second, b"season 2").unwrap();
        assert_eq!(
            free_path(&first).unwrap(),
            dir.path().join("Episode 01.3.mkv")
        );

        assert_eq!(std::fs::read(&first).unwrap(), b"season 1");
    }

    #[test]
    fn archiving_a_source_with_the_longest_name_finds_a_free_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let first = dir.path().join(format!("{}.mkv", "ä".repeat(125)));
        std::fs::write(&first, b"first").unwrap();

        let second = free_path(&first).unwrap();
        assert!(second.file_name().unwrap().len() <= 255);
        assert!(second.to_string_lossy().ends_with(".2.mkv"));
        std::fs::write(&second, b"second").unwrap();
    }

    #[test]
    fn archiving_the_last_episode_removes_its_empty_folders_but_not_the_profile() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        let season = profile.join("Show").join("Season 1");
        std::fs::create_dir_all(&season).unwrap();
        std::fs::write(profile.join("encode.toml"), b"").unwrap();
        std::fs::write(season.join("Episode 01.mkv"), b"e1").unwrap();
        std::fs::write(season.join("Episode 02.mkv"), b"e2").unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = |name: &str| Job {
            encode_toml: profile.join("encode.toml"),
            source_file: season.join(name),
            rel_dir: PathBuf::from("Show/Season 1"),
            delivered: false,
        };

        archive_source(&job("Episode 01.mkv"), &ctx).unwrap();
        assert!(
            season.is_dir(),
            "a folder still holding a video was removed"
        );

        archive_source(&job("Episode 02.mkv"), &ctx).unwrap();
        assert!(!profile.join("Show").exists());
        assert!(profile.is_dir());
        let archived = ctx.input_dir.join("processed/Show/Season 1");
        assert_eq!(
            std::fs::read(archived.join("Episode 02.mkv")).unwrap(),
            b"e2"
        );
    }

    #[test]
    fn the_archiving_a_stop_cut_short_is_finished_on_a_later_scan() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        std::fs::create_dir_all(&profile).unwrap();
        let source = profile.join("film.mkv");
        std::fs::write(&source, b"video").unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: profile.join("encode.toml"),
            source_file: source.clone(),
            rel_dir: PathBuf::new(),
            delivered: true,
        };
        let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film");
        temp.claim_source(&source, "film").unwrap();
        std::fs::write(temp.chunk_path("00001"), b"chunk").unwrap();
        temp.mark_delivered(false).unwrap();

        let processed = ctx.input_dir.join("processed");
        std::fs::write(&processed, b"a file where the folder belongs").unwrap();
        assert!(finish_delivery(&job, &ctx).is_err());
        assert!(source.exists() && temp.awaits_archiving(&source));
        assert!(
            !RETRIES.due(&job),
            "archiving that failed is tried again on the very next scan"
        );
        assert!(RETRIES.due_at(&job, Instant::now() + POLL));

        std::fs::remove_file(&processed).unwrap();
        finish_delivery(&job, &ctx).unwrap();
        assert_eq!(std::fs::read(processed.join("film.mkv")).unwrap(), b"video");
        assert!(!source.exists() && !temp.path.exists());
        assert!(RETRIES.due(&job));
    }

    #[test]
    fn a_part_name_that_is_a_symlink_is_replaced_and_its_target_spared() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let (source, part, other) = (
            dir.path().join("film.mkv"),
            dir.path().join("film.mkv.part"),
            dir.path().join("other.mkv"),
        );
        std::fs::write(&source, b"video").unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::fs::write(&other, b"finished encode").unwrap();
        std::os::unix::fs::symlink(&other, &part).unwrap();

        copy_to_new(&source, &part).unwrap();
        assert!(!part.is_symlink());
        assert_eq!(std::fs::read(&part).unwrap(), b"video");
        assert_eq!(
            std::fs::metadata(&part).unwrap().permissions().mode() & 0o7777,
            0o640
        );
        assert_eq!(std::fs::read(&other).unwrap(), b"finished encode");

        std::fs::write(
            &part,
            b"the rest of an aborted copy, longer than the source",
        )
        .unwrap();
        copy_to_new(&source, &part).unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), b"video");
    }

    #[test]
    fn only_an_original_already_gone_leaves_its_copy_in_place() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let (gone, kept) = (dir.path().join("gone.mkv"), dir.path().join("kept.mkv"));
        std::fs::write(&kept, b"video").unwrap();
        remove_original(&gone, &kept).unwrap();
        assert_eq!(std::fs::read(&kept).unwrap(), b"video");

        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        let (source, copy) = (locked.join("film.mkv"), dir.path().join("copy.mkv"));
        std::fs::write(&source, b"video").unwrap();
        std::fs::write(&copy, b"video").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = remove_original(&source, &copy);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if result.is_ok() {
            return; // running as root, where the folder's mode stops nobody
        }
        assert!(source.exists() && !copy.exists());
    }

    #[test]
    fn publishing_replaces_nothing_but_an_empty_leftover_or_a_dangling_link() {
        let dir = tempfile::TempDir::new().unwrap();
        let (from, to) = (dir.path().join("muxed.mkv"), dir.path().join("film.mkv"));

        std::fs::write(&from, b"encode").unwrap();
        publish(&from, &to, "film").unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"encode");
        assert!(!from.exists());

        std::fs::write(&from, b"second").unwrap();
        std::fs::write(&to, b"").unwrap();
        publish(&from, &to, "film").unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"second");
        assert!(!from.exists());

        std::fs::write(&from, b"third").unwrap();
        std::fs::remove_file(&to).unwrap();
        std::os::unix::fs::symlink(dir.path().join("nothing"), &to).unwrap();
        publish(&from, &to, "film").unwrap();
        assert!(!to.is_symlink());
        assert_eq!(std::fs::read(&to).unwrap(), b"third");

        std::fs::write(&from, b"fourth").unwrap();
        std::fs::write(&to, b"").unwrap();
        rename_unless_finished(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"fourth");

        std::fs::write(&from, b"encode").unwrap();
        std::fs::write(&to, b"someone else's").unwrap();
        let err = publish(&from, &to, "film").unwrap_err();
        assert!(
            format!("{err:#}").contains("output already exists"),
            "{err:#}"
        );
        assert!(!is_transient(&err));
        assert_eq!(std::fs::read(&to).unwrap(), b"someone else's");
        assert!(from.exists());

        let err = rename_unless_finished(&from, &to).unwrap_err();
        assert!(
            format!("{err:#}").contains("output already exists"),
            "{err:#}"
        );
        assert_eq!(std::fs::read(&to).unwrap(), b"someone else's");
        assert!(from.exists());
    }

    #[test]
    fn an_output_that_cannot_be_examined_is_not_replaced() {
        let dir = tempfile::TempDir::new().unwrap();
        let (from, to) = (dir.path().join("muxed.mkv"), dir.path().join("film.mkv"));
        std::fs::write(&from, b"encode").unwrap();
        std::os::unix::fs::symlink(&to, &to).unwrap();

        assert!(publish(&from, &to, "film").is_err());
        assert!(rename_unless_finished(&from, &to).is_err());
        assert!(to.is_symlink());
        assert_eq!(std::fs::read(&from).unwrap(), b"encode");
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

        let err = wait_for_stable(&path, "film").unwrap_err();
        assert!(is_transient(&err), "got: {err:#}");
    }

    #[test]
    fn a_marker_is_written_only_for_a_job_that_really_failed() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("film.mkv"), b"data").unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: profile.join("encode.toml"),
            source_file: profile.join("film.mkv"),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let marker = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film").failed_path;

        let err = anyhow::anyhow!("encoder exited with status 1");
        handle_failure(&job, &ctx, "film", &err, true, None);
        assert!(!marker.exists(), "a shutdown wrote a failure marker");

        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::Error::new(Transient).context("ffprobe timed out"),
            false,
            None,
        );
        assert!(
            !marker.exists(),
            "a transient failure wrote a failure marker"
        );

        handle_failure(&job, &ctx, "film", &err, false, None);
        assert!(marker.exists(), "a real failure wrote no marker");
        assert!(
            std::fs::read_to_string(&marker)
                .unwrap()
                .contains("status 1")
        );
    }

    #[test]
    fn a_failure_whose_marker_cannot_be_written_waits_like_a_transient_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let show = dir.path().join("input").join("p").join("Show");
        std::fs::create_dir_all(&show).unwrap();
        std::fs::write(show.join("film.mkv"), b"data").unwrap();
        std::fs::create_dir_all(dir.path().join("output")).unwrap();
        std::fs::write(
            dir.path().join("output").join("Show"),
            b"a file where the folder belongs",
        )
        .unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: dir.path().join("input").join("p").join("encode.toml"),
            source_file: show.join("film.mkv"),
            rel_dir: PathBuf::from("Show"),
            delivered: false,
        };
        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::anyhow!("no video track found"),
            false,
            None,
        );
        assert!(
            !RETRIES.due(&job),
            "the job runs again on the very next scan"
        );
        assert!(RETRIES.due_at(&job, Instant::now() + POLL));
    }

    #[test]
    fn a_marker_holds_until_the_profile_it_was_written_under_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("film.mkv"), b"data").unwrap();
        let toml = profile.join("encode.toml");
        std::fs::write(
            &toml,
            "encoder = \"svt-av1\"\n[encoder_params]\nprest = 6\n",
        )
        .unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: toml.clone(),
            source_file: profile.join("film.mkv"),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film");

        let ran_under = crate::resume::profile_id(&toml);
        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::anyhow!("Unprocessed tokens: --prest"),
            false,
            ran_under.as_deref(),
        );
        assert!(temp.failed_path.exists());
        assert!(
            !temp.failed_under_another_profile(&toml),
            "the marker does not hold under its own profile"
        );

        std::fs::write(
            &toml,
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 6\n",
        )
        .unwrap();
        assert!(
            temp.failed_under_another_profile(&toml),
            "the fix of the profile did not lift the marker"
        );

        // A marker from before the record existed, or one the profile could not be read for, stays.
        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::anyhow!("no video track found"),
            false,
            None,
        );
        assert!(temp.failed_path.exists() && !temp.failed_profile_path.exists());
        assert!(!temp.failed_under_another_profile(&toml));

        temp.clear_failed();
        assert!(!temp.failed_path.exists());
    }

    #[test]
    fn a_source_replaced_mid_job_is_retried_and_not_locked_out() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        std::fs::create_dir_all(&profile).unwrap();
        let source = profile.join("film.mkv");
        std::fs::write(&source, b"first").unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: profile.join("encode.toml"),
            source_file: source.clone(),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film");
        temp.claim_source(&source, "film").unwrap();
        let claimed = temp.recorded_id();

        std::fs::write(&source, b"a longer replacement").unwrap();
        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::anyhow!("the index does not match the source file"),
            false,
            None,
        );
        assert!(!temp.failed_path.exists(), "the replacement was locked out");
        assert_eq!(temp.recorded_id(), claimed);
    }
}
