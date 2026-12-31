mod chunk;
mod deliver;
mod failure;
mod frames;
mod picture;
mod probe;
mod profile;
mod remux;
mod timing;

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use crate::config::{Config, VideoMode};
use crate::encode::EncodeOptions;
use crate::hdr::DynamicHdr;
use crate::resume::{CrfCache, DoneFile, SceneEntry, TempDir};
use crate::scanner::Job;
use crate::{audio, encode, scene, source, target_quality, workers};

use chunk::{WorkerCtx, encode_one, measure_finished};
use deliver::{MuxVideo, finalize};
use frames::{
    leading_frames, shift_scenes, shown_offset_ms, transport_stream_needs_copy,
    transport_stream_packets, validate_scene_list,
};
use picture::{SourceGrain, compute_output_params, source_film_grain, untagged_hd_colors};
use probe::{probe_source_byte_index, probe_source_video, wait_for_stable};
use profile::{
    discard_encode_state, discard_file, fingerprint_args, invalidate_stale_cache,
    profile_fingerprint, sweep_probe_leftovers,
};
use remux::{avi_copy_start, frame_accurate_source, matroska_copy, open_indexed};
use timing::{
    above_60_fps, corrected_rate, even_out, film_rate, header_rate, pulldown_runs, reduced_rate,
    vfr_timestamps, write_timestamps,
};

pub use deliver::{done_summary, finish_delivery, format_duration, format_size};
pub use failure::{
    ATTEMPTS, BESIDE_JOB, Killed, RETRIES, Refused, Transient, handle_failure, is_transient, reason,
};

pub struct JobContext {
    pub input_dir: PathBuf,
    pub output_dir: PathBuf,
    pub poll: std::time::Duration,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done,
    /// The file is still being copied or gone, or avet is stopping.
    NotStarted,
}

fn accepted_config(encode_toml: &Path) -> Result<Config> {
    let config = Config::from_file(encode_toml).map_err(|e| {
        let gone = e.chain().any(|c| {
            c.downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
        });
        if gone || is_transient(&e) {
            e.context(Transient)
        } else {
            e.context(Refused).context(Transient)
        }
    })?;
    let refused = match audio::missing_encoder(&config.audio)? {
        None if config.avet.video == VideoMode::Encode => encode::refused_settings(&config)?,
        missing => missing,
    };
    if let Some(said) = refused {
        return Err(anyhow::anyhow!("{said} ({})", encode_toml.display())
            .context(Refused)
            .context(Transient));
    }
    RETRIES.accepted(encode_toml);
    crate::notify::accepted(&crate::scanner::profile_name(encode_toml));
    Ok(config)
}

fn kept_codec(job: &Job, config: &Config) -> Result<Option<String>> {
    if config.avet.video == VideoMode::Copy || config.avet.copy_codecs.is_empty() {
        return Ok(None);
    }
    match probe_source_video(&job.source_file) {
        Ok(video) => Ok(Some(video.codec)
            .filter(|codec| config.avet.copy_codecs.iter().any(|c| c.name() == codec))),
        Err(e) if is_transient(&e) => Err(e),
        Err(_) => Ok(None),
    }
}

/// Tries every profile that is new or edited, so an error in one does not wait for the videos before it.
pub fn check_profiles(jobs: &[Job], ctx: &JobContext) {
    static CHECKING: Mutex<()> = Mutex::new(());
    let _one_at_a_time = CHECKING.lock();
    let mut checked = std::collections::BTreeSet::new();
    for job in jobs.iter().filter(|job| !job.delivered) {
        if ATTEMPTS.stopping() {
            return;
        }
        if RETRIES.refused(job) || !checked.insert(&job.encode_toml) {
            continue;
        }
        let profile = crate::resume::profile_id(&job.encode_toml);
        if let Err(e) = accepted_config(&job.encode_toml)
            && e.downcast_ref::<Refused>().is_some()
        {
            failure::refuse_profile(job, ctx, &e, profile.as_deref());
        }
    }
}

pub fn run(job: &Job, ctx: &JobContext, others_wait: bool) -> Result<Outcome> {
    let started = Instant::now();
    let config = {
        let _doing = crate::status::doing("checking the encoder settings");
        accepted_config(&job.encode_toml)?
    };
    let stem = job.stem();
    let check_gpu = |copies: bool| match &config.target_quality {
        Some(_) if !copies => {
            let _doing = crate::status::doing("checking the GPU");
            target_quality::ensure_available()
                .context(Transient)
                .map(Some)
        }
        _ => Ok(None),
    };
    // Before the wait, which a setup without a GPU would pay for every video on every scan.
    let may_copy = config.avet.video == VideoMode::Copy || !config.avet.copy_codecs.is_empty();
    let mut gpu = check_gpu(may_copy)?;

    let stable = match wait_for_stable(&job.source_file, stem, others_wait) {
        Err(_) if job.source_file.try_exists().is_ok_and(|exists| !exists) => {
            tracing::info!("[{stem}] not starting, the file is gone");
            return Ok(Outcome::NotStarted);
        }
        Err(e) if !is_transient(&e) => {
            let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), stem);
            let _ = temp.claim_source(&job.source_file, stem);
            return Err(e);
        }
        stable => stable?,
    };
    if ATTEMPTS.stopping() {
        tracing::info!("[{stem}] not starting, avet is stopping");
        return Ok(Outcome::NotStarted);
    }
    if !stable {
        tracing::info!("[{stem}] still being written - looking again later");
        return Ok(Outcome::NotStarted);
    }
    let kept = kept_codec(job, &config)?;
    let copies = config.avet.video == VideoMode::Copy || kept.is_some();
    if gpu.is_none() {
        gpu = check_gpu(copies)?;
    }
    tracing::info!("[{stem}] starting {}", job.source_file.display());
    crate::status::source_size(&job.source_file);

    let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), stem);
    temp.claim_source(&job.source_file, stem)?;
    temp.clear_failed();
    let _ = std::fs::remove_file(&temp.delivered_path);
    let mut attempt = ATTEMPTS.start(&temp)?;

    if let Some(codec) = kept {
        tracing::info!("[{stem}] the video is {codec}, which copy_codecs keeps: copying it");
    }
    let result = if copies {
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
    result.map(|()| Outcome::Done)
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
    if config.avet.video == VideoMode::Copy && !ignored.is_empty() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_that_cannot_be_read_is_refused_and_a_missing_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("encode.toml");
        let refused = || {
            let e = accepted_config(&toml).unwrap_err();
            assert!(is_transient(&e));
            e.downcast_ref::<Refused>().is_some()
        };
        assert!(!refused());
        std::fs::write(&toml, b"[avet]\nvideo = \"copy\" # f\xfcr\n").unwrap();
        assert!(refused());
        std::fs::write(&toml, "[avet]\nvideo = 1\n").unwrap();
        assert!(refused());
        std::fs::write(&toml, "[avet]\nvideo = \"copy\"\n").unwrap();
        accepted_config(&toml).unwrap();
    }

    fn scene(index: usize, start: u64, end: u64) -> SceneEntry {
        SceneEntry {
            index,
            start_frame: start,
            end_frame: end,
        }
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
        let err = run(&job, &ctx, false).unwrap_err();
        assert!(format!("{err:#}").contains("avet.scale"), "got: {err:#}");
        assert!(is_transient(&err), "got: {err:#}");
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
    fn copied_video_names_every_picture_option_it_ignores() {
        let profile = "[avet]\nvideo = \"copy\"\ncrop = true\nkeyint = true\nscale = 1080\nbit_depth = 10\nfilm_grain = true\n";
        let config = Config::from_str_for_test(profile).unwrap();
        assert_eq!(
            ignored_video_opts(&config.avet),
            ["crop", "keyint", "scale", "bit_depth", "film_grain"]
        );
    }
}
