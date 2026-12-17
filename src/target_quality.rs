use anyhow::{Context, Result, anyhow, bail};
use std::collections::HashMap;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

use crate::config::{Config, TargetQualityConfig};
use crate::encode::{self, EncodeOptions};
use crate::ext::{external_bin, reap};
use crate::ffms2::{Crop, OpenOpts, VideoSource};
use crate::resume::SceneEntry;

// CRF granularity of the SVT-AV1 encoders (and the HDR fork): quarter steps.
const CRF_STEP: f64 = 0.25;

// Seed the first step only; measured on 4K HDR SVT-AV1 near the target zone.
const NOMINAL_JOD_PER_CRF: f64 = 0.025;
const NOMINAL_LN_SIZE_PER_CRF: f64 = 0.07;

const CAMBI_PERCENTILE: f64 = 95.0;

/// libvmaf refuses CAMBI for a picture with both sides below this (`CAMBI_MIN_WIDTH_HEIGHT`).
pub const CAMBI_MIN_SIDE: u32 = 216;

/// The display CVVDP scores against. Vship takes pixels-per-degree from the model's own
/// resolution, never from the content, so the model has to carry the comparison's size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayModel {
    width: u32,
    height: u32,
    diagonal_inches: f64,
    hdr: bool,
}

/// A 16:9 panel of 30 inches at twice its height, the geometry of Vship's own standard models.
const DISPLAY_INCHES: f64 = 30.0;
const DISPLAY_DISTANCE_M: &str = "0.7472";

impl DisplayModel {
    /// Peak luminance as in Vship's own models, both in the dark room of its HDR one. An SDR
    /// source measures ~2.5 JOD low against an HDR display, so the two are kept apart.
    pub fn config_json(&self) -> String {
        let (colorspace, max_luminance) = if self.hdr {
            ("HDR", "1500")
        } else {
            ("sRGB", "200")
        };
        format!(
            "{{\"{}\":{{\"name\":\"avet\",\"resolution\":[{},{}],\"colorspace\":\"{colorspace}\",\
             \"viewing_distance_meters\":{DISPLAY_DISTANCE_M},\"diagonal_size_inches\":{:.3},\
             \"max_luminance\":{max_luminance},\"contrast\":1000000,\"E_ambient\":10,\
             \"k_refl\":0.005}}}}",
            Self::KEY,
            self.width,
            self.height,
            self.diagonal_inches
        )
    }

    /// The name the config is looked up under; without it FFVship keeps its own default.
    pub const KEY: &'static str = "avet";

    pub fn describe(&self) -> String {
        let kind = if self.hdr { "HDR" } else { "SDR" };
        format!("{}x{} {kind}", self.width, self.height)
    }

    /// The same picture in other pixels: it keeps the place on the panel it had.
    pub fn scaled(self, (width, height): (u32, u32)) -> Self {
        DisplayModel {
            width,
            height,
            ..self
        }
    }
}

/// HDR by the signaled transfer, at the resolution the two files are compared at. `frame`
/// fills the panel as far as its shape allows, and a crop of it keeps the pixel size.
pub fn display_model_for(
    width: u32,
    height: u32,
    frame: (u32, u32),
    hdr_args: &[String],
) -> DisplayModel {
    let hdr = matches!(signaled_transfer(hdr_args), Some("16" | "18"));
    let unit = DISPLAY_INCHES / 16f64.hypot(9.0);
    let pitch = (16.0 * unit / f64::from(frame.0)).min(9.0 * unit / f64::from(frame.1));
    let diagonal_inches = pitch * f64::from(width).hypot(f64::from(height));
    DisplayModel {
        width,
        height,
        diagonal_inches,
        hdr,
    }
}

fn signaled_transfer(hdr_args: &[String]) -> Option<&str> {
    crate::encode::arg_value(hdr_args, "--transfer-characteristics")
}

/// A Vulkan device reported by FFVship.
#[derive(Clone, Debug)]
pub struct GpuSelection {
    pub id: u32,
    pub label: String,
    /// False for a software rasterizer (llvmpipe); target_quality rejects those.
    pub hardware: bool,
}

impl GpuSelection {
    pub fn describe(&self) -> String {
        format!("gpu {} {}", self.id, self.label)
    }
}

/// A software Vulkan device is rejected: CVVDP on the CPU is too slow to be practical.
pub fn ensure_available() -> Result<GpuSelection> {
    const HINT: &str = "Pass /dev/dri for an Intel or AMD GPU, or gpus: all for NVIDIA.";

    let mut cmd = std::process::Command::new(external_bin("FFVship"));
    cmd.arg("--list-gpu");
    let out = crate::ext::output_with_timeout(&mut cmd, 120, "FFVship --list-gpu")
        .context("is the FFVship tool bundled?")?;
    // With no usable Vulkan driver at all, FFVship aborts creating the instance.
    if !out.status.success() {
        bail!(
            "target_quality requires a GPU, but FFVship could not initialize Vulkan:\n{}\n{HINT}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let devices = list_gpus(&String::from_utf8_lossy(&out.stdout));
    if let Some(g) = first_usable(&devices, software_gpu_allowed(), passes_kernel_check) {
        return Ok(g.clone());
    }
    let hardware: Vec<&str> = devices
        .iter()
        .filter(|d| d.hardware)
        .map(|d| d.label.as_str())
        .collect();
    match devices.first() {
        _ if !hardware.is_empty() => bail!(
            "target_quality requires a GPU, but none passes Vship's own check: {}. {HINT}",
            hardware.join(", ")
        ),
        Some(g) => bail!(
            "target_quality requires a GPU, but FFVship found only a software Vulkan device ({}). {HINT}",
            g.label
        ),
        None => bail!("target_quality requires a GPU, but FFVship found no Vulkan device. {HINT}"),
    }
}

pub fn software_gpu_allowed() -> bool {
    std::env::var_os("AVET_SOFTWARE_GPU").is_some_and(|v| v == "1")
}

fn first_usable(
    devices: &[GpuSelection],
    software: bool,
    passes: impl Fn(u32) -> bool,
) -> Option<&GpuSelection> {
    devices
        .iter()
        .find(|d| (d.hardware || software) && passes(d.id))
}

/// `--list-gpu` also lists devices Vship refuses to run on, such as one without 64-bit shader integers.
fn passes_kernel_check(id: u32) -> bool {
    let mut cmd = std::process::Command::new(external_bin("FFVship"));
    cmd.args(["--gpu-info", "--gpu-id", &id.to_string()]);
    crate::ext::output_with_timeout(&mut cmd, 120, "FFVship --gpu-info").is_ok_and(|out| {
        out.status.success()
            && String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|l| l.trim() == "Passes Kernel Check: 1")
    })
}

fn list_gpus(list: &str) -> Vec<GpuSelection> {
    let mut devices: Vec<GpuSelection> = Vec::new();
    for line in list.lines() {
        let Some(rest) = line.trim().strip_prefix("GPU ") else {
            continue;
        };
        let Some((id_str, name)) = rest.split_once(':') else {
            continue;
        };
        let Ok(id) = id_str.trim().parse::<u32>() else {
            continue;
        };
        let label = name.trim().to_string();
        let low = label.to_lowercase();
        let hardware =
            !low.contains("llvmpipe") && !low.contains("software") && !low.contains("swrast");
        devices.push(GpuSelection {
            id,
            label,
            hardware,
        });
    }
    devices
}

pub struct ProbeContext<'a> {
    pub source: &'a Path,
    pub index: &'a Path,
    pub temp_dir: &'a Path,
    pub config: &'a Config,
    pub opts: &'a EncodeOptions,
    pub tq: &'a TargetQualityConfig,
    /// HDR or SDR as first signaled, then as FFVship read the source.
    pub display_model: &'a Mutex<DisplayModel>,
    pub source_rgb: bool,
    pub gpu_id: u32,
    /// Held around FFVship: a second run on the same GPU adds VRAM, not throughput.
    pub gpu_lock: &'a Mutex<()>,
    /// Source dimensions, needed to turn avet crop (offset+size) into FFVship edge crops.
    pub source_width: u32,
    pub source_height: u32,
    pub n_threads: usize,
    pub stem: &'a str,
    /// Cumulative source byte sizes by frame (len = frames + 1); empty disables the cap.
    pub source_byte_index: &'a [u64],
}

#[derive(Clone, Copy)]
struct Probe {
    crf: f64,
    jod: f64,
    cambi: Option<Cambi>,
    size_pct: f64,
}

/// The encode's own CAMBI, and how far it lies above that of the encoder input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cambi {
    pub score: f64,
    pub diff: f64,
}

impl Probe {
    fn scores(&self) -> String {
        scores(self.jod, self.cambi)
    }
}

/// What a probe has to hold, the size cap aside.
#[derive(Clone, Copy)]
struct Floor {
    jod: f64,
    max_cambi: Option<f64>,
    max_cambi_diff: Option<f64>,
}

impl Floor {
    fn new(tq: &TargetQualityConfig) -> Self {
        Floor {
            jod: tq.jod,
            max_cambi: tq.max_cambi,
            max_cambi_diff: tq.max_cambi_diff,
        }
    }

    fn needs_cambi(&self, jod: f64) -> bool {
        (self.max_cambi.is_some() || self.max_cambi_diff.is_some()) && jod >= self.jod
    }

    fn holds(&self, p: &Probe) -> bool {
        let under = |limit: Option<f64>, value: fn(&Cambi) -> f64| {
            limit.is_none_or(|m| p.cambi.is_some_and(|c| value(&c) <= m))
        };
        p.jod >= self.jod
            && under(self.max_cambi, |c| c.score)
            && under(self.max_cambi_diff, |c| c.diff)
    }
}

fn scores(jod: f64, cambi: Option<Cambi>) -> String {
    match cambi {
        Some(c) => format!("JOD {jod:.3}, CAMBI {:.2} (+{:.2})", c.score, c.diff),
        None => format!("JOD {jod:.3}"),
    }
}

/// Why the search settled on its CRF, for logging.
pub enum SolveOutcome {
    /// Highest CRF that holds the floor within the size cap.
    Met,
    /// Size cap forced a higher CRF than the floor allowed; the floor is not held.
    CapBinding,
    /// Floor unreachable in the CRF range; best-quality probe used.
    FloorUnreachable,
    /// Every probe over the size cap; the smallest one used.
    OverCap { floor_held: bool },
    /// `max_probes` ran out with the search still open; the best probe so far used.
    ProbesSpent,
}

pub struct SolveResult {
    pub crf: f64,
    pub jod: f64,
    pub cambi: Option<Cambi>,
    pub size_pct: f64,
    pub outcome: SolveOutcome,
}

impl SolveResult {
    pub fn scores(&self) -> String {
        scores(self.jod, self.cambi)
    }
}

/// A chunk's encoder input as a file: FFVship resizes an encode to its source, so a scaled or mirrored one is held against this.
pub struct Reference(PathBuf);

impl Reference {
    pub const PREFIX: &'static str = "reference_";

    pub fn write(ctx: &ProbeContext, scene: &SceneEntry) -> Result<Option<Self>> {
        crate::ffms2::take_resized();
        if !uses_reference(ctx.opts) {
            if !seek_misreads(ctx, scene)? {
                return Ok(None);
            }
            tracing::info!(
                "[{}] chunk {} starts near the end of the file: measured against a reference",
                ctx.stem,
                scene.padded_index()
            );
        }
        Self::write_file(ctx, scene).map(Some)
    }

    fn write_file(ctx: &ProbeContext, scene: &SceneEntry) -> Result<Self> {
        crate::status::phase("preparing", "reference".into());
        let reference = Reference(ctx.temp_dir.join(format!(
            "{}{}.mkv",
            Self::PREFIX,
            scene.padded_index()
        )));
        encode::write_reference(
            ctx.source,
            ctx.index,
            scene,
            &reference.0,
            ctx.config,
            ctx.opts,
        )
        .with_context(|| format!("write the reference of chunk {:05}", scene.index + 1))?;
        Ok(reference)
    }

    /// FFVship copies every frame with the line size of the source's first, so a chunk read at another size needs a file.
    fn after_resized_read(ctx: &ProbeContext, scene: &SceneEntry) -> Result<Option<Self>> {
        if !crate::ffms2::take_resized() {
            return Ok(None);
        }
        tracing::info!(
            "[{}] chunk {} has frames of another size: measured against a reference",
            ctx.stem,
            scene.padded_index()
        );
        Self::write_file(ctx, scene).map(Some)
    }

    /// For a chunk finished in an earlier run, whose frames nothing has read in this one.
    pub fn for_finished(ctx: &ProbeContext, scene: &SceneEntry) -> Result<Option<Self>> {
        if let Some(reference) = Self::write(ctx, scene)? {
            return Ok(Some(reference));
        }
        VideoSource::open(
            ctx.source,
            ctx.index,
            OpenOpts {
                target_bit_depth: ctx.opts.target_bit_depth,
                keep_subsampling: false,
            },
        )
        .context("open FFMS2 VideoSource")?
        .write_y4m_range(
            &mut std::io::sink(),
            scene.start_frame,
            scene.end_frame,
            None,
            None,
        )
        .with_context(|| format!("read chunk {:05} from the source", scene.index + 1))?;
        Self::after_resized_read(ctx, scene)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Reference {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn solve_chunk_crf(
    ctx: &ProbeContext,
    scene: &SceneEntry,
    reference: Option<&Reference>,
) -> Result<SolveResult> {
    let lo = ctx.tq.min_crf as f64;
    let hi = ctx.tq.max_crf as f64;
    let key = scene.padded_index();
    let mut n = 0u32;
    let mut resized = None;

    solve(ctx.tq, seed_crf(ctx.config, lo, hi), &mut |crf| {
        n += 1;
        crate::status::phase("probing", format!("{n}/{} · crf {crf}", ctx.tq.max_probes));
        let probe = probe_once(ctx, scene, crf, reference, &mut resized)?;
        tracing::debug!(
            "[{}] chunk {key} probe {n}/{} crf {crf} gives {}, {:.0}% size",
            ctx.stem,
            ctx.tq.max_probes,
            probe.scores(),
            probe.size_pct
        );
        Ok(probe)
    })
}

/// Highest CRF holding the floor, or the lowest fitting the size cap where that lies above it.
/// A probe says "go up" while it holds the floor or is over the cap, and both fall with the CRF.
fn solve(
    tq: &TargetQualityConfig,
    seed: f64,
    probe_at: &mut dyn FnMut(f64) -> Result<Probe>,
) -> Result<SolveResult> {
    let lo = tq.min_crf as f64;
    let hi = tq.max_crf as f64;
    let floor = Floor::new(tq);
    let cap = tq.max_encoded_percent;

    let mut pts: Vec<Probe> = Vec::new();
    let mut crf = round_to_step(seed, lo, hi);
    let mut spent = false;
    loop {
        let probe = probe_at(crf)?;
        pts.push(probe);
        let n = pts.len() as u32;
        let settled = n >= tq.min_probes
            && floor.holds(&probe)
            && probe.jod <= floor.jod + tq.tolerance
            && probe.size_pct <= cap;
        if settled {
            break;
        }
        if n >= tq.max_probes {
            spent = next_probe(&pts, &floor, cap, lo, hi, true).is_some();
            break;
        }
        match next_probe(&pts, &floor, cap, lo, hi, n + 1 == tq.max_probes) {
            Some(next) => crf = next,
            None => break,
        }
    }
    let mut res = decide(&pts, &floor, cap, lo);
    if spent && !matches!(res.outcome, SolveOutcome::Met) {
        res.outcome = SolveOutcome::ProbesSpent;
    }
    Ok(res)
}

fn seed_crf(config: &Config, lo: f64, hi: f64) -> f64 {
    config
        .encoder_params
        .get("crf")
        .and_then(|v| match v {
            toml::Value::Integer(i) => Some(*i as f64),
            toml::Value::Float(f) => Some(*f),
            toml::Value::String(s) => s.parse().ok(),
            _ => None,
        })
        .unwrap_or((lo + hi) / 2.0)
        .clamp(lo, hi)
}

/// Both readings carry the probe preset's bias; the final encode can come out larger.
fn probe_once(
    ctx: &ProbeContext,
    scene: &SceneEntry,
    crf: f64,
    reference: Option<&Reference>,
    resized: &mut Option<Reference>,
) -> Result<Probe> {
    let tag = format!("{}_{crf}", scene.padded_index());
    let probe = ctx.temp_dir.join(format!("probe_{tag}.ivf"));
    let overrides = encode::EncodeOverrides {
        crf: Some(crf),
        preset: Some(ctx.tq.probe_preset),
    };
    let from_reference = |reference: &Reference| {
        crate::status::encoder_writes(&probe, false);
        encode::encode_reference(
            reference.path(),
            scene,
            &probe,
            ctx.config,
            ctx.opts,
            overrides,
        )
    };
    let size_bytes = match reference.or(resized.as_ref()) {
        Some(reference) => from_reference(reference),
        None => encode_probe(ctx, scene, &probe, overrides).and_then(|size| {
            *resized = Reference::after_resized_read(ctx, scene)?;
            resized.as_ref().map_or(Ok(size), from_reference)
        }),
    }
    // Nothing else in the temp dir's housekeeping knows about probe files.
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&probe);
    })
    .with_context(|| format!("probe encode crf {crf}"))?;
    let reference = reference.or(resized.as_ref());

    let jod = score(ctx, scene, &probe, &tag, reference).and_then(|score| match score.mismatch {
        Some(readings) => {
            bail!("FFVship reads {readings}, so its score would compare two different pictures")
        }
        None => Ok(score.jod),
    });
    let result = jod.and_then(|jod| {
        let cambi = Floor::new(ctx.tq)
            .needs_cambi(jod)
            .then(|| measure_cambi(ctx, scene, &probe, &tag, reference))
            .transpose()?;
        Ok((jod, cambi))
    });
    let _ = std::fs::remove_file(&probe);
    let (jod, cambi) =
        result.with_context(|| format!("measure chunk {:05} at crf {crf}", scene.index + 1))?;
    let size_pct = chunk_size_pct(
        size_bytes,
        ctx.source_byte_index,
        scene.start_frame,
        scene.end_frame,
    );
    Ok(Probe {
        crf,
        jod,
        cambi,
        size_pct,
    })
}

fn encode_probe(
    ctx: &ProbeContext,
    scene: &SceneEntry,
    probe: &Path,
    overrides: encode::EncodeOverrides,
) -> Result<u64> {
    crate::status::encoder_writes(probe, false);
    encode::encode_chunk(
        ctx.source,
        ctx.index,
        scene,
        probe,
        ctx.config,
        &probe_opts(ctx),
        overrides,
    )
}

/// A probe read against the source itself has to look to FFVship like the source does.
fn probe_opts(ctx: &ProbeContext) -> EncodeOptions {
    let mut opts = EncodeOptions {
        dynamic_hdr: Default::default(),
        hdr10plus_frames: None,
        deinterlace: None,
        ..ctx.opts.clone()
    };
    for (flag, value) in source_reading_tags(&ctx.opts.hdr_args, ctx.source_height, ctx.source_rgb)
    {
        opts.hdr_args.extend([flag.to_string(), value.to_string()]);
    }
    opts
}

/// The tags an encode read against the source needs on top of the source's own.
fn source_reading_tags(
    hdr_args: &[String],
    source_height: u32,
    source_rgb: bool,
) -> Vec<(&'static str, &'static str)> {
    let signaled = |flag: &str| hdr_args.iter().any(|a| a == flag);
    let mut tags = Vec::new();
    // FFVship guesses an untagged matrix from the height, the source's uncropped one included.
    if !signaled("--matrix-coefficients") {
        tags.push((
            "--matrix-coefficients",
            if source_height > 650 { "1" } else { "5" },
        ));
    }
    // It takes untagged RGB for sRGB with BT.709 primaries, and guesses both from the matrix on the encode.
    for (flag, srgb) in [
        ("--transfer-characteristics", "13"),
        ("--color-primaries", "1"),
    ] {
        if source_rgb && !signaled(flag) {
            tags.push((flag, srgb));
        }
    }
    tags
}

/// The same tags as ffmpeg's av1_metadata filter sets them in a finished encode.
fn av1_metadata_filter(tags: &[(&str, &str)]) -> Option<String> {
    let options: Vec<String> = tags
        .iter()
        .map(|(flag, value)| {
            format!(
                "{}={value}",
                flag.trim_start_matches("--").replace('-', "_")
            )
        })
        .collect();
    (!options.is_empty()).then(|| format!("av1_metadata={}", options.join(":")))
}

/// FFVship would hold a deinterlaced encode against the source's combed frames, and only a reference has none.
pub fn measurable(opts: &EncodeOptions) -> bool {
    opts.deinterlace.is_none() || uses_reference(opts)
}

fn uses_reference(opts: &EncodeOptions) -> bool {
    opts.scale.is_some() || opts.mirror.is_some() || opts.linear_decode
}

/// RGB stays on the source: its reference is the 4:2:0 conversion, whose loss the score has to include.
fn seek_misreads(ctx: &ProbeContext, scene: &SceneEntry) -> Result<bool> {
    if ctx.source_rgb {
        return Ok(false);
    }
    let frames = match ctx.source_byte_index.len() {
        0 => u64::from(
            VideoSource::open(ctx.source, ctx.index, OpenOpts::default())
                .context("open FFMS2 VideoSource")?
                .info
                .num_frames,
        ),
        n => n as u64 - 1,
    };
    Ok(starts_near_end(
        scene.start_frame,
        frames,
        ffvship_threads(),
    ))
}

/// FFMS2 with many decoder threads lands a frame off after a seek close to the end of the file.
fn starts_near_end(start: u64, frames: u64, threads: u64) -> bool {
    start + threads.saturating_mul(3).max(64) >= frames
}

/// FFVship's `std::thread::hardware_concurrency`, in libstdc++ glibc's get_nprocs, which ignores a cpuset.
fn ffvship_threads() -> u64 {
    unsafe extern "C" {
        fn get_nprocs() -> std::os::raw::c_int;
    }
    u64::try_from(unsafe { get_nprocs() }).unwrap_or(0)
}

/// The finished chunk as it will play, which the probes at another preset only estimate.
pub fn measure_final(
    ctx: &ProbeContext,
    scene: &SceneEntry,
    chunk: &Path,
    reference: Option<&Reference>,
) -> Option<f64> {
    if !measurable(ctx.opts) {
        return None;
    }
    let tag = format!("{}_final", scene.padded_index());
    let tagged = ctx.temp_dir.join(format!("probe_{tag}.ivf"));
    let _cleanup = Cleanup(vec![tagged.clone()]);
    let resized =
        match reference.map_or_else(|| Reference::after_resized_read(ctx, scene), |_| Ok(None)) {
            Ok(resized) => resized,
            Err(e) => {
                tracing::warn!(
                    "[{}] chunk {}: could not measure the finished encode: {e:#}",
                    ctx.stem,
                    scene.padded_index()
                );
                return None;
            }
        };
    let reference = reference.or(resized.as_ref());
    let measured = match reference {
        Some(_) => score(ctx, scene, chunk, &tag, reference),
        None => tag_as_probed(ctx, chunk, &tagged)
            .and_then(|copied| score(ctx, scene, if copied { &tagged } else { chunk }, &tag, None)),
    };
    match measured {
        Ok(Score {
            jod,
            mismatch: None,
        }) => Some(jod),
        Ok(Score {
            mismatch: Some(readings),
            ..
        }) => {
            tracing::warn!(
                "[{}] chunk {}: not measured, FFVship reads {readings}",
                ctx.stem,
                scene.padded_index()
            );
            None
        }
        Err(e) => {
            tracing::warn!(
                "[{}] chunk {}: could not measure the finished encode: {e:#}",
                ctx.stem,
                scene.padded_index()
            );
            None
        }
    }
}

/// A copy of `chunk` with its probes' tags in `copy`, false where they add none. The encode itself keeps its own.
fn tag_as_probed(ctx: &ProbeContext, chunk: &Path, copy: &Path) -> Result<bool> {
    let Some(filter) = av1_metadata_filter(&source_reading_tags(
        &ctx.opts.hdr_args,
        ctx.source_height,
        ctx.source_rgb,
    )) else {
        return Ok(false);
    };
    let mut cmd = std::process::Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"])
        .arg(chunk)
        .args([
            "-map", "0:v:0", "-c", "copy", "-bsf:v", &filter, "-f", "ivf",
        ])
        .arg(copy);
    let out = crate::ext::output_with_timeout(&mut cmd, 600, "ffmpeg av1_metadata")?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg av1_metadata",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    Ok(true)
}

struct Score {
    jod: f64,
    mismatch: Option<String>,
}

fn score(
    ctx: &ProbeContext,
    scene: &SceneEntry,
    distorted: &Path,
    tag: &str,
    reference: Option<&Reference>,
) -> Result<Score> {
    let grainless = without_grain(ctx, scene, distorted, tag)?;
    let distorted = grainless.as_ref().map_or(distorted, |g| g.0[0].as_path());
    let _gpu = ctx.gpu_lock.lock().unwrap();
    crate::status::phase("measuring", "CVVDP".into());
    let measured = |display_model| {
        measure(&MeasureOpts {
            distorted,
            reference: reference.map(Reference::path),
            source: ctx.source,
            index: ctx.index,
            work_dir: ctx.temp_dir,
            start: scene.start_frame,
            crop: ctx.opts.crop,
            source_width: ctx.source_width,
            source_height: ctx.source_height,
            frames: scene.frame_count(),
            display_model,
            gpu_id: ctx.gpu_id,
            stem: ctx.stem,
            tag,
        })
    };

    let model = *ctx.display_model.lock().unwrap();
    let (mut jod, readings) = measured(model)?;
    let Some((source, encoded)) = readings else {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!("FFVship did not say how it read the files - its scores go unchecked")
        });
        return Ok(Score {
            jod,
            mismatch: None,
        });
    };
    // Vship takes a BT.2020 matrix without a transfer for PQ, whatever the file signals.
    if source.hdr() != model.hdr {
        let model = DisplayModel {
            hdr: source.hdr(),
            ..model
        };
        let mut shared = ctx.display_model.lock().unwrap();
        if shared.hdr != model.hdr {
            tracing::info!(
                "[{}] target quality: FFVship reads the source as {}, display {}",
                ctx.stem,
                source.transfer,
                model.describe()
            );
            *shared = model;
        }
        drop(shared);
        jod = measured(model)?.0;
    }
    let mismatch = (!source.same_picture(&encoded))
        .then(|| format!("the source as {source} and the encode as {encoded}"));
    Ok(Score { jod, mismatch })
}

/// The encode without the film grain a player adds on top, which FFVship cannot leave out.
fn without_grain(
    ctx: &ProbeContext,
    scene: &SceneEntry,
    encode: &Path,
    tag: &str,
) -> Result<Option<Cleanup>> {
    let header = crate::av1::sequence_header(encode)?;
    if !header.film_grain {
        return Ok(None);
    }
    crate::status::phase("preparing", "decoding without film grain".into());
    tracing::debug!("[{}] {tag}: measured without its film grain", ctx.stem);
    let path = ctx.temp_dir.join(format!("grainless_{tag}.mkv"));
    let grainless = Cleanup(vec![path.clone()]);
    let mut cmd = std::process::Command::new(external_bin("ffmpeg"));
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-export_side_data",
        "film_grain",
        "-i",
    ])
    .arg(encode)
    .args([
        "-map",
        "0:v:0",
        "-fps_mode",
        "passthrough",
        "-c:v",
        "ffv1",
        "-level",
        "3",
        "-g",
        "1",
        "-color_range",
        if header.full_range { "pc" } else { "tv" },
        "-f",
        "matroska",
    ])
    .arg(&path);
    let out = crate::ext::output_with_timeout(
        &mut cmd,
        1800 + scene.frame_count(),
        "ffmpeg without film grain",
    )?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg without film grain",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    Ok(Some(grainless))
}

#[derive(Debug, Default, PartialEq)]
struct Reading {
    family: String,
    range: String,
    matrix: String,
    transfer: String,
    primaries: String,
}

impl Reading {
    fn hdr(&self) -> bool {
        matches!(self.transfer.as_str(), "PQ" | "HLG")
    }

    /// RGB reaches the encoder as limited-range BT.470BG YUV, so there only the light compares.
    fn same_picture(&self, encoded: &Reading) -> bool {
        self.transfer == encoded.transfer
            && self.primaries == encoded.primaries
            && (self.family == "RGB"
                || (self.matrix == encoded.matrix && self.range == encoded.range))
    }
}

impl std::fmt::Display for Reading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {} range, matrix {}, transfer {}, primaries {}",
            self.family, self.range, self.matrix, self.transfer, self.primaries
        )
    }
}

fn parse_readings(stdout: &str) -> Option<(Reading, Reading)> {
    let (mut source, mut encoded) = (Reading::default(), Reading::default());
    let mut current: Option<&mut Reading> = None;
    for line in stdout.lines() {
        if line.contains("Source-Colorspace") {
            current = Some(&mut source);
        } else if line.contains("Encoded-Colorspace") {
            current = Some(&mut encoded);
        } else if let (Some(reading), Some((key, value))) =
            (current.as_deref_mut(), line.split_once(": "))
        {
            let field = match key.trim() {
                "Color Family" => &mut reading.family,
                "Range" => &mut reading.range,
                "YUV Matrix" => &mut reading.matrix,
                "Transfer Function" => &mut reading.transfer,
                "Primaries" => &mut reading.primaries,
                _ => continue,
            };
            *field = value.trim().to_string();
        }
    }
    let complete = |r: &Reading| {
        ![&r.family, &r.range, &r.matrix, &r.transfer, &r.primaries]
            .iter()
            .any(|v| v.is_empty())
    };
    (complete(&source) && complete(&encoded)).then_some((source, encoded))
}

/// Percent of the source's own bytes for these frames; 0 when the index is missing.
pub fn chunk_size_pct(encoded: u64, cum: &[u64], start: u64, end: u64) -> f64 {
    match (cum.get(start as usize), cum.get(end as usize + 1)) {
        (Some(lo), Some(hi)) if hi > lo => encoded as f64 / (hi - lo) as f64 * 100.0,
        _ => 0.0,
    }
}

/// A CRF strictly inside the bracket, or None once the bracket is one step wide.
fn next_probe(pts: &[Probe], floor: &Floor, cap: f64, lo: f64, hi: f64, last: bool) -> Option<f64> {
    let go_up = |p: &Probe| floor.holds(p) || p.size_pct > cap;
    // Every probe lies inside the bracket of its time, so sorted by CRF the two kinds never mix.
    let mut by_crf = pts.to_vec();
    by_crf.sort_by(|x, y| x.crf.total_cmp(&y.crf));
    let split = by_crf.iter().filter(|p| go_up(p)).count();
    let below = split.checked_sub(1).map(|i| by_crf[i]);
    let above = by_crf.get(split).copied();
    // An end no probe has set yet lies one step outside the range, which leaves the bound a candidate.
    let a = below.map_or(lo - CRF_STEP, |p| p.crf);
    let b = above.map_or(hi + CRF_STEP, |p| p.crf);
    if b - a <= CRF_STEP + 1e-9 {
        return None;
    }

    // The line through the two bracket ends, else through the two probes nearest the open end.
    let i = split.saturating_sub(1).min(by_crf.len().saturating_sub(2));
    let (p, q) = (by_crf[i], by_crf.get(i + 1));
    let open_end = if above.is_none() {
        f64::INFINITY
    } else {
        f64::NEG_INFINITY
    };
    let crossing = |value: fn(&Probe) -> f64, nominal: f64, target: f64| {
        let slope = q.map_or(nominal, |q| (value(q) - value(&p)) / (q.crf - p.crf));
        if slope < -1e-9 {
            p.crf + (target - value(&p)) / slope
        } else {
            open_end
        }
    };
    // Each estimate rounds toward the side its constraint can pick.
    let c_floor = match (below, above) {
        (Some(l), _) if !floor.holds(&l) => None,
        // Banding failed the upper end, and it has no slope to follow.
        (_, Some(u)) if u.jod >= floor.jod => Some((a + b) / 2.0),
        _ => Some(
            (crossing(|p| p.jod, -NOMINAL_JOD_PER_CRF, floor.jod) / CRF_STEP + 1e-6).floor()
                * CRF_STEP,
        ),
    };
    let c_cap = below.filter(|l| l.size_pct > cap).map(|_| {
        (crossing(|p| p.size_pct.ln(), -NOMINAL_LN_SIZE_PER_CRF, cap.ln()) / CRF_STEP - 1e-6).ceil()
            * CRF_STEP
    });
    let guess = c_floor
        .into_iter()
        .chain(c_cap)
        .fold(f64::NEG_INFINITY, f64::max);

    // A bracket with both ends probed may lag bisection by one probe, except on the last one.
    let room = ((hi - lo + 2.0 * CRF_STEP) / 2f64.powi(pts.len() as i32 - 1)).max((b - a) / 2.0);
    let paced = below.is_some() && above.is_some() && !last;
    let next = if paced {
        guess.clamp(b - room, a + room)
    } else {
        guess
    };
    Some(round_to_step(next, a + CRF_STEP, b - CRF_STEP))
}

fn round_to_step(v: f64, lo: f64, hi: f64) -> f64 {
    ((v / CRF_STEP).round() * CRF_STEP).clamp(lo, hi)
}

/// Highest CRF holding both, else the floor gives way to the cap, else the smallest chunk.
fn decide(pts: &[Probe], floor: &Floor, cap: f64, lo: f64) -> SolveResult {
    let res = |p: Probe, outcome| SolveResult {
        crf: p.crf,
        jod: p.jod,
        cambi: p.cambi,
        size_pct: p.size_pct,
        outcome,
    };
    if let Some(p) = pts
        .iter()
        .filter(|p| floor.holds(p) && p.size_pct <= cap)
        .max_by(|a, b| a.crf.total_cmp(&b.crf))
        .copied()
    {
        return res(p, SolveOutcome::Met);
    }

    // Nothing holds both, so the cap wins. CVVDP is not monotonic in CRF.
    // The search does not go below a probe over the cap, so only min_crf proves the floor out of reach.
    if let Some(p) = pts
        .iter()
        .filter(|p| p.size_pct <= cap)
        .max_by(|a, b| a.jod.total_cmp(&b.jod))
        .copied()
    {
        let out_of_reach =
            !pts.iter().any(|p| floor.holds(p)) && pts.iter().any(|p| p.crf <= lo + 1e-9);
        let outcome = if out_of_reach || !pts.iter().any(|p| p.size_pct > cap) {
            SolveOutcome::FloorUnreachable
        } else {
            SolveOutcome::CapBinding
        };
        return res(p, outcome);
    }

    // Every probe over the cap: the smallest chunk is the closest thing to honoring it.
    pts.iter()
        .min_by(|a, b| a.size_pct.total_cmp(&b.size_pct))
        .map(|&p| {
            res(
                p,
                SolveOutcome::OverCap {
                    floor_held: floor.holds(&p),
                },
            )
        })
        .unwrap_or(SolveResult {
            crf: lo,
            jod: f64::NAN,
            cambi: None,
            size_pct: f64::NAN,
            outcome: SolveOutcome::FloorUnreachable,
        })
}

struct MeasureOpts<'a> {
    distorted: &'a Path,
    /// Holds the chunk's frames from 0 and at the encode's size, where the source does neither.
    reference: Option<&'a Path>,
    source: &'a Path,
    /// avet's existing FFMS2 index for the source, reused read-only by FFVship.
    index: &'a Path,
    work_dir: &'a Path,
    /// First source frame of the chunk; the probe holds those frames from 0.
    start: u64,
    frames: u64,
    crop: Option<Crop>,
    source_width: u32,
    source_height: u32,
    display_model: DisplayModel,
    gpu_id: u32,
    stem: &'a str,
    /// Unique suffix for the per-measurement json file.
    tag: &'a str,
}

/// Removes its paths on drop so the json never lingers after a measurement.
struct Cleanup(Vec<PathBuf>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// A driver reset, a GPU in use by something else or a lost device all come back on their
/// own; anything else FFVship reports is a verdict on the file.
fn gpu_error(what: &str, status: std::process::ExitStatus, stderr: &str) -> anyhow::Error {
    let err = crate::ext::tool_error(what, status, stderr);
    if err.downcast_ref::<crate::job::Transient>().is_none() && gpu_side(stderr) {
        return err.context(crate::job::Transient);
    }
    err
}

/// Vship reports as `VshipException`, then `<type>: <text>`. The other types are about the input.
fn gpu_side(stderr: &str) -> bool {
    const DEVICE: [&str; 7] = [
        "OutOfVRAM",
        "OutOfRAM",
        "InternalError",
        "DeviceCountError",
        "NoDeviceDetected",
        "BadDeviceArgument",
        "BadDeviceCode",
    ];
    let mut lines = stderr.lines();
    let reported = std::iter::from_fn(|| {
        lines.find(|l| l.trim() == "VshipException")?;
        lines.next()
    })
    .any(|l| {
        l.split_once(':')
            .is_some_and(|(kind, _)| DEVICE.contains(&kind.trim()))
    });
    // FFVship's own check of the buffer it asks Vship for, which names no type.
    reported || stderr.contains("Pinned buffer allocation failed")
}

/// FFVship crops the source to match and resizes on a mismatch; its last cumulative
/// JOD is the chunk score.
fn measure(m: &MeasureOpts) -> Result<(f64, Option<(Reading, Reading)>)> {
    let json = m.work_dir.join(format!("cvvdp_{}.json", m.tag));
    let _cleanup = Cleanup(vec![json.clone()]);
    create_score_file(&json)?;

    let mut cmd = std::process::Command::new(external_bin("FFVship"));
    match m.reference {
        Some(reference) => cmd.arg("-s").arg(reference),
        None => cmd
            .arg("-s")
            .arg(m.source)
            .arg("--source-index")
            .arg(m.index),
    };
    cmd.arg("-e")
        .arg(m.distorted)
        .args(measure_args(m))
        .arg("--json")
        .arg(&json);

    // A wedged GPU takes the worker with it, and nothing above would notice.
    let mut out = crate::ext::output_with_timeout(&mut cmd, 1800 + m.frames, "FFVship")?;
    // FFVship now and then fails glibc's heap check, and the same measurement runs again cleanly.
    if out.status.signal() == Some(signal_hook::consts::SIGABRT) {
        let said = crate::ext::tail(&String::from_utf8_lossy(&out.stderr), 5);
        tracing::warn!(
            "[{}] FFVship aborted, measuring once more{}",
            m.stem,
            if said.is_empty() {
                String::new()
            } else {
                format!(":\n{said}")
            }
        );
        create_score_file(&json)?;
        out = crate::ext::output_with_timeout(&mut cmd, 1800 + m.frames, "FFVship")?;
    }
    if !out.status.success() {
        return Err(gpu_error(
            "FFVship",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }

    let jod = parse_cvvdp(&read_metric_json(&json, "FFVship")?)?;
    Ok((jod, parse_readings(&String::from_utf8_lossy(&out.stdout))))
}

/// Everything but the file paths. The probe holds the chunk's frames from 0, and avet's
/// crop is offset and size where FFVship wants per-edge amounts.
fn measure_args(m: &MeasureOpts) -> Vec<String> {
    let mut args: Vec<String> = ["-m", "CVVDP"].iter().map(|s| (*s).to_string()).collect();
    args.extend([
        "--displayModel".into(),
        DisplayModel::KEY.to_string(),
        "--displayConfig".into(),
        m.display_model.config_json(),
        "--gpu-id".into(),
        m.gpu_id.to_string(),
        "--verbose".into(),
    ]);
    if m.reference.is_some() {
        return args;
    }
    args.extend([
        "--start".into(),
        m.start.to_string(),
        "--encoded-offset".into(),
        format!("-{}", m.start),
    ]);
    if let Some(c) = m.crop {
        args.extend([
            "--cropLeftSource".into(),
            c.x.to_string(),
            "--cropTopSource".into(),
            c.y.to_string(),
            "--cropRightSource".into(),
            m.source_width.saturating_sub(c.x + c.w).to_string(),
            "--cropBottomSource".into(),
            m.source_height.saturating_sub(c.y + c.h).to_string(),
        ]);
    }
    args
}

/// FFVship and vmaf word a failed open without its cause, and vmaf exits 0.
fn create_score_file(path: &Path) -> Result<()> {
    std::fs::File::create(path)
        .map(drop)
        .with_context(|| format!("create {}", path.display()))
}

fn read_metric_json(path: &Path, what: &str) -> Result<String> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("read {what} json: {}", path.display()))?;
    if serde_json::from_str::<serde::de::IgnoredAny>(&raw).is_err_and(|e| e.is_eof()) {
        return Err(anyhow::Error::new(crate::job::Transient).context(format!(
            "{what} left {} empty or cut short - is the disk full?",
            path.display()
        )));
    }
    Ok(raw)
}

/// CVVDP JSON is `[[cum], [cum], ...]`; the last row is the whole clip's score.
fn parse_cvvdp(raw: &str) -> Result<f64> {
    let rows: Vec<Vec<f64>> = serde_json::from_str(raw).context("parse FFVship CVVDP json")?;
    rows.last()
        .and_then(|r| r.last())
        .copied()
        .ok_or_else(|| anyhow!("FFVship CVVDP json had no scores"))
}

/// libvmaf's full-reference CAMBI clamps the per-frame diff at 0, so banding the source
/// already had costs nothing there.
fn measure_cambi(
    ctx: &ProbeContext,
    scene: &SceneEntry,
    probe: &Path,
    tag: &str,
    reference: Option<&Reference>,
) -> Result<Cambi> {
    let timeout_secs = 1800 + scene.frame_count();
    crate::status::phase("measuring", "CAMBI".into());

    // Not in the temp dir: a share without Unix extensions has no FIFOs.
    let fifo = Fifo::create(&std::env::temp_dir(), &format!("cambi_{tag}.y4m"))?;
    let json = ctx.temp_dir.join(format!("cambi_{tag}.json"));
    let _cleanup = Cleanup(vec![json.clone()]);
    create_score_file(&json)?;
    // O_RDWR on a Linux FIFO never blocks, so neither child hangs opening its end, and
    // dropping it is what lets vmaf see EOF, or the decoder EPIPE, once the other is gone.
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo.path)
        .with_context(|| format!("open {}", fifo.path.display()))?;

    let mut cmd = std::process::Command::new(external_bin("vmaf"));
    cmd.args(["--reference", "/dev/stdin", "--distorted"])
        .arg(&fifo.path)
        .args(cambi_args(ctx.opts, ctx.n_threads))
        .arg("--output")
        .arg(&json)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut vmaf = crate::ext::spawn(&mut cmd, "vmaf")?;
    let mut cmd = std::process::Command::new(external_bin("ffmpeg"));
    // CAMBI only scores flat areas, and synthesized grain leaves none: it would read 0.
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-export_side_data",
        "film_grain",
        "-i",
    ])
    .arg(probe)
    .args([
        "-map",
        "0:v:0",
        "-fps_mode",
        "passthrough",
        "-strict",
        "-1",
        "-f",
        "yuv4mpegpipe",
    ])
    .arg(&fifo.path)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    let mut decoder = match crate::ext::spawn(&mut cmd, "ffmpeg probe decoder") {
        Ok(c) => c,
        Err(e) => {
            reap(&mut vmaf);
            return Err(e);
        }
    };

    let sink = vmaf.stdin.take().expect("reference input is piped");
    let (source, index, opts) = (
        ctx.source.to_path_buf(),
        ctx.index.to_path_buf(),
        ctx.opts.clone(),
    );
    let (start, end) = (scene.start_frame, scene.end_frame);
    let reference = reference.map(|r| r.path().to_path_buf());
    let writer = std::thread::spawn(move || -> Result<()> {
        if let Some(reference) = reference {
            return pipe_reference(&reference, &opts, sink);
        }
        let mut vs = VideoSource::open(
            &source,
            &index,
            OpenOpts {
                target_bit_depth: opts.target_bit_depth,
                keep_subsampling: false,
            },
        )
        .context("open FFMS2 VideoSource")?;
        vs.info.fps_num = opts.fps_num;
        vs.info.fps_den = opts.fps_den;
        let mut out = std::io::BufWriter::with_capacity(256 * 1024, sink);
        vs.write_y4m_range(&mut out, start, end, opts.crop, None)
    });

    let vmaf_err = crate::ext::drain_text(vmaf.stderr.take());
    let dec_err = crate::ext::drain_text(decoder.stderr.take());

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    let mut hold = Some(hold);
    let (mut vmaf_status, mut dec_status) = (None, None);
    while vmaf_status.is_none() || dec_status.is_none() {
        if vmaf_status.is_none() {
            vmaf_status = vmaf.try_wait().context("wait for vmaf")?;
        }
        if dec_status.is_none() {
            dec_status = decoder
                .try_wait()
                .context("wait for ffmpeg probe decoder")?;
        }
        if vmaf_status.is_some() || dec_status.is_some() {
            hold = None;
        }
        if vmaf_status.is_none() || dec_status.is_none() {
            if std::time::Instant::now() >= deadline {
                reap(&mut vmaf);
                reap(&mut decoder);
                return Err(anyhow::Error::new(crate::job::Transient).context(format!(
                    "vmaf did not finish within {timeout_secs}s - killed"
                )));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    drop(hold);
    let write_res = writer
        .join()
        .unwrap_or_else(|_| Err(anyhow!("Y4M writer panicked")));
    let (vmaf_err, dec_err) = (vmaf_err.join(), dec_err.join());

    // Status first: any of them dying turns the others' writes into a broken pipe. vmaf
    // scores a decoder that stopped early on the frames it got, so its success is not enough.
    let failed: Vec<anyhow::Error> = [
        ("ffmpeg probe decoder", dec_status, dec_err),
        ("vmaf", vmaf_status, vmaf_err),
    ]
    .into_iter()
    .filter_map(|(what, status, stderr)| {
        let status = status.filter(|s| !s.success())?;
        Some(crate::ext::tool_error(
            what,
            status,
            &stderr.unwrap_or_default(),
        ))
    })
    .collect();
    if !failed.is_empty() {
        let transient = failed
            .iter()
            .any(|e| e.downcast_ref::<crate::job::Transient>().is_some());
        let killed = failed
            .iter()
            .any(|e| e.downcast_ref::<crate::job::Killed>().is_some());
        let mut err = anyhow!(
            "{}",
            failed
                .iter()
                .map(|e| e.root_cause().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        );
        if let Some(cause) = encode::feed_failure(write_res) {
            err = err.context(format!("reading the source failed first: {cause}"));
        }
        if killed {
            err = err.context(crate::job::Killed);
        }
        return Err(if transient {
            err.context(crate::job::Transient)
        } else {
            err
        });
    }
    write_res.context("write Y4M reference to vmaf")?;

    parse_cambi(&read_metric_json(&json, "vmaf")?)
}

/// A reader that went away first comes back as the broken pipe the Y4M writer would report.
fn pipe_reference(
    reference: &Path,
    opts: &EncodeOptions,
    sink: std::process::ChildStdin,
) -> Result<()> {
    let mut decoder = encode::spawn_reference_decoder(reference, opts, Stdio::from(sink))?;
    let stderr = crate::ext::drain_text(decoder.stderr.take());
    let status = decoder
        .wait()
        .context("wait for ffmpeg reference decoder")?;
    let stderr = stderr.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    if stderr.contains("Broken pipe") {
        return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into());
    }
    Err(crate::ext::tool_error(
        "ffmpeg reference decoder",
        status,
        &stderr,
    ))
}

/// CAMBI's visibility thresholds come in BT.1886 and PQ; HLG is measured as BT.1886.
fn cambi_feature(hdr_args: &[String]) -> &'static str {
    match signaled_transfer(hdr_args) {
        Some("16") => "cambi=full_ref=true:eotf=pq",
        _ => "cambi=full_ref=true",
    }
}

fn cambi_args(opts: &EncodeOptions, n_threads: usize) -> Vec<String> {
    vec![
        "--no_prediction".into(),
        "--threads".into(),
        n_threads.to_string(),
        "--feature".into(),
        cambi_feature(&opts.hdr_args).into(),
        "--json".into(),
    ]
}

fn parse_cambi(raw: &str) -> Result<Cambi> {
    #[derive(serde::Deserialize)]
    struct Root {
        frames: Vec<Frame>,
    }
    #[derive(serde::Deserialize)]
    struct Frame {
        metrics: HashMap<String, f64>,
    }

    let root: Root = serde_json::from_str(raw).context("parse vmaf CAMBI json")?;
    let (mut scores, mut diffs) = (Vec::new(), Vec::new());
    for frame in &root.frames {
        let m = &frame.metrics;
        diffs.push(
            *m.get("cambi_full_reference")
                .context("vmaf json has no cambi_full_reference")?,
        );
        // libvmaf appends non-default options to every one of these names: the encode's
        // own score becomes `cambi_eotf_pq`, and the other two can follow.
        let mut found = m.iter().filter(|(k, _)| {
            k.starts_with("cambi")
                && !k.starts_with("cambi_source")
                && !k.starts_with("cambi_full_reference")
        });
        let score = found.next().context("vmaf json has no CAMBI score")?;
        if found.next().is_some() {
            bail!("vmaf json has more than one CAMBI score, so none of them can be read");
        }
        scores.push(*score.1);
    }
    if scores.is_empty() {
        bail!("vmaf json has no CAMBI frames");
    }
    Ok(Cambi {
        score: worst_frames(&mut scores),
        diff: worst_frames(&mut diffs),
    })
}

fn worst_frames(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let rank = (values.len() as f64 * CAMBI_PERCENTILE / 100.0).ceil() as usize;
    values[rank.clamp(1, values.len()) - 1]
}

/// A FIFO in a directory only this user can enter, both removed on drop.
struct Fifo {
    dir: PathBuf,
    path: PathBuf,
}

impl Fifo {
    /// The directory gets a name nobody can guess, as anyone can take a name in a shared temp dir first.
    fn create(parent: &Path, name: &str) -> Result<Self> {
        use std::hash::BuildHasher;
        use std::os::unix::fs::DirBuilderExt;

        // std seeds RandomState from the OS's random source.
        let key = std::collections::hash_map::RandomState::new().hash_one(std::process::id());
        let dir = parent.join(format!("avet_{key:016x}"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .with_context(|| format!("create {}", dir.display()))?;
        let fifo = Fifo {
            path: dir.join(name),
            dir,
        };
        make_fifo(&fifo.path)?;
        Ok(fifo)
    }
}

impl Drop for Fifo {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

fn make_fifo(path: &Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn mkfifo(path: *const std::os::raw::c_char, mode: u32) -> std::os::raw::c_int;
    }
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes())
        .with_context(|| format!("NUL byte in path: {}", path.display()))?;
    if unsafe { mkfifo(cpath.as_ptr(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("create fifo {}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
