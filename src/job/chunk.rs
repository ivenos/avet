use anyhow::Result;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use super::deliver::format_duration;
use super::failure::ATTEMPTS;
use crate::config::Config;
use crate::encode::EncodeOptions;
use crate::resume::{CrfCache, DoneFile, SceneEntry, TempDir};
use crate::{encode, target_quality};

pub(super) struct WorkerCtx<'a> {
    pub(super) source: &'a Path,
    pub(super) temp: &'a TempDir,
    pub(super) config: &'a Config,
    pub(super) opts: &'a EncodeOptions,
    pub(super) tq_display_model: Option<Mutex<target_quality::DisplayModel>>,
    pub(super) tq_gpu_id: Option<u32>,
    pub(super) gpu_lock: Mutex<()>,
    pub(super) source_width: u32,
    pub(super) source_height: u32,
    pub(super) crf_cache: Option<CrfCache>,
    pub(super) threads_per_worker: usize,
    pub(super) stem: &'a str,
    pub(super) total_chunks: usize,
    pub(super) total_frames: u64,
    /// Cumulative source byte sizes by frame for the size cap; empty when unused.
    pub(super) source_byte_index: Vec<u64>,
    pub(super) done: DoneFile,
    pub(super) completed_chunks: AtomicUsize,
    pub(super) completed_frames: AtomicU64,
    pub(super) resumed_frames: u64,
    pub(super) encode_started: Instant,
    /// Set when a chunk fails, so queued workers return instead of starting.
    pub(super) cancel: AtomicBool,
}

pub(super) fn encode_one(w: &WorkerCtx, scene: &SceneEntry) -> Result<()> {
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

pub(super) fn restore_film_grain(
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

pub(super) fn measure_finished(w: &WorkerCtx, scene: &SceneEntry) -> Result<()> {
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
