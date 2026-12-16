use anyhow::{Context, Result, bail};
use av_scenechange::{DetectionOptions, DetectionResults, SceneDetectionSpeed, av_decoders};
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::config::{SceneDetectionConfig, SceneDetectionSpeedConfig};
use crate::ext::external_bin;
use crate::ffms2::{Crop, PixelSubsampling};
use crate::hdr::HdrInfo;
use crate::resume::SceneEntry;

// FFmpeg n9.1 decodes H.264 through Vulkan with errors that carry over into the following frames.
const VULKAN_VIDEO_CODECS: [&str; 3] = ["hevc", "av1", "vp9"];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuFrames {
    pub crop: Option<Crop>,
    pub scale: Option<(u32, u32)>,
    pub subsampling: PixelSubsampling,
    pub bit_depth: u32,
}

#[derive(Debug, Clone, PartialEq)]
struct VulkanDevice {
    index: usize,
    name: String,
}

pub fn detect(
    source_file: &Path,
    cfg: &SceneDetectionConfig,
    vf_filter: Option<&str>,
    gpu: Option<GpuFrames>,
    fps: f64,
    stem: &str,
) -> Result<Vec<SceneEntry>> {
    let hdr = crate::hdr::detect(source_file)?;
    let on_cpu = || {
        let mut cmd = cpu_command(
            source_file,
            vf_filter,
            cfg.downscale_height,
            hdr.matrix_without_swscale,
        );
        run(&mut cmd, cfg, false, stem)
    };
    let results = match gpu
        .filter(|g| gpu_decodes(&hdr, g))
        .and_then(|g| Some((g, vulkan_device()?)))
    {
        Some((frames, device)) => {
            tracing::info!("[{stem}] scene detection decodes on {}", device.name);
            let mut cmd = gpu_command(source_file, &frames, &device, cfg.downscale_height);
            match run(&mut cmd, cfg, true, stem) {
                Ok(results) => results,
                Err(e) if crate::job::is_transient(&e) => return Err(e),
                Err(e) => {
                    let reason = format!("{e:#}");
                    tracing::info!(
                        "[{stem}] {} could not decode the source, scene detection decodes on the CPU: {}",
                        device.name,
                        reason.lines().next().unwrap_or_default()
                    );
                    tracing::debug!("[{stem}] scene detection on the GPU: {reason}");
                    on_cpu()?
                }
            }
        }
        None => on_cpu()?,
    };

    let scenes = build_scene_entries(&results.scene_changes, results.frame_count.max(1));

    Ok(match cfg.effective_extra_split_frames(fps) {
        Some(max) => apply_extra_split(scenes, max),
        None => scenes,
    })
}

/// 8 or 10-bit 4:2:0, which Vulkan Video decodes and swscale converts after the download.
fn gpu_decodes(hdr: &HdrInfo, frames: &GpuFrames) -> bool {
    VULKAN_VIDEO_CODECS.contains(&hdr.codec_name.as_str())
        && !hdr.not_yuv
        && !hdr.matrix_without_swscale
        && frames.subsampling == PixelSubsampling::Yuv420
        && frames.bit_depth <= 10
}

fn vulkan_device() -> Option<VulkanDevice> {
    let mut cmd = std::process::Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "verbose"])
        .args(["-init_hw_device", "vulkan"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "nullsrc",
            "-frames:v",
            "1",
            "-f",
            "null",
            "-",
        ]);
    let out =
        crate::ext::output_with_timeout(&mut cmd, 30, "ffmpeg listing the Vulkan devices").ok()?;
    first_hardware_device(
        &String::from_utf8_lossy(&out.stderr),
        crate::target_quality::software_gpu_allowed(),
    )
}

/// The listing hwcontext_vulkan logs before it opens a device, numbered as `-init_hw_device` counts.
fn first_hardware_device(log: &str, software: bool) -> Option<VulkanDevice> {
    log.lines()
        .map(|line| line.split_once("] ").map_or(line, |(_, msg)| msg).trim())
        .skip_while(|msg| *msg != "GPU listing:")
        .skip(1)
        .map_while(listed_device)
        .find(|(_, kind)| software || *kind != "software")
        .map(|(device, _)| device)
}

fn listed_device(msg: &str) -> Option<(VulkanDevice, &str)> {
    let (index, rest) = msg.split_once(": ")?;
    let (rest, _id) = rest.strip_suffix(')')?.rsplit_once(" (0x")?;
    let (name, kind) = rest.strip_suffix(')')?.rsplit_once(" (")?;
    Some((
        VulkanDevice {
            index: index.parse().ok()?,
            name: name.to_string(),
        },
        kind,
    ))
}

fn cpu_command(
    source_file: &Path,
    vf_filter: Option<&str>,
    downscale_height: Option<u32>,
    retag_matrix: bool,
) -> Command {
    let mut vf = build_detection_vf(vf_filter, downscale_height);
    if retag_matrix {
        vf = Some(with_convertible_matrix(vf));
    }
    let mut cmd = Command::new(external_bin("ffmpeg"));
    // FFMS2 decodes in storage orientation and without a container's crop: the crop filter's frame.
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-noautorotate",
        "-apply_cropping",
        "codec",
    ])
    .arg("-i")
    .arg(source_file)
    .args(["-map", "0:v:0"]);
    if let Some(ref vf) = vf {
        cmd.args(["-vf", vf]);
    }
    y4m_output(&mut cmd);
    cmd
}

fn gpu_command(
    source_file: &Path,
    frames: &GpuFrames,
    device: &VulkanDevice,
    downscale_height: Option<u32>,
) -> Command {
    let mut cmd = Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-noautorotate"])
        .args(["-init_hw_device", &format!("vulkan=vk:{}", device.index)])
        .args(["-hwaccel", "vulkan", "-hwaccel_device", "vk"])
        .args([
            "-hwaccel_output_format",
            "vulkan",
            "-apply_cropping",
            "codec",
        ])
        .arg("-i")
        .arg(source_file)
        .args(["-map", "0:v:0"])
        .args(["-vf", &build_gpu_vf(frames, downscale_height)]);
    y4m_output(&mut cmd);
    cmd
}

fn y4m_output(cmd: &mut Command) {
    cmd.args(["-pix_fmt", "yuv420p"])
        // yuv4mpegpipe is not a VFR muxer: without this, frames are dropped or doubled.
        .args(["-fps_mode", "passthrough"])
        .args(["-f", "yuv4mpegpipe", "pipe:1"]);
}

/// On a GPU frame the crop filter only records the rectangle, which scale_vulkan then cuts out.
fn build_gpu_vf(frames: &GpuFrames, downscale_height: Option<u32>) -> String {
    [
        frames.crop.map(|c| c.to_filter()),
        Some(match frames.scale {
            Some((w, h)) => format!("scale_vulkan=w={w}:h={h}"),
            None => "scale_vulkan".to_string(),
        }),
        downscale_height.map(|h| format!("scale_vulkan=w=-2:h=min(ih\\,{h})")),
        // hwdownload takes the first of a list of formats, so only the decoder's own may follow.
        Some(format!(
            "hwdownload,format={}",
            if frames.bit_depth > 8 {
                "p010le"
            } else {
                "nv12"
            }
        )),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(",")
}

fn run(
    cmd: &mut Command,
    cfg: &SceneDetectionConfig,
    clean: bool,
    stem: &str,
) -> Result<DetectionResults> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut ffmpeg = crate::ext::spawn(cmd, "ffmpeg for scene detection")?;

    let stdout = ffmpeg.stdout.take().expect("ffmpeg stdout unavailable");
    let stderr_handle = crate::ext::drain_text(ffmpeg.stderr.take());
    let reader: Box<dyn Read> = Box::new(BufReader::new(stdout));

    // ffmpeg's message is the only useful part of an "init y4m decoder" failure.
    let abort = |mut ffmpeg: std::process::Child,
                 handle: std::thread::JoinHandle<String>,
                 e: anyhow::Error| {
        let exited = crate::ext::exit_within(&mut ffmpeg, std::time::Duration::from_secs(2));
        let _ = ffmpeg.kill();
        let _ = ffmpeg.wait();
        let stderr = handle.join().unwrap_or_default();
        if let Some(status) = exited.filter(|s| crate::ext::stopped_from_outside("ffmpeg", *s)) {
            return Err(crate::ext::tool_error(
                "ffmpeg for scene detection",
                status,
                &stderr,
            ));
        }
        match stderr.trim() {
            "" => Err(e),
            s => Err(e.context(format!("ffmpeg: {s}"))),
        }
    };

    let y4m_dec = match y4m::decode(reader).context("init y4m decoder") {
        Ok(d) => d,
        Err(e) => return abort(ffmpeg, stderr_handle, e),
    };
    tracing::debug!(
        "[{stem}] scene detection on {}x{}",
        y4m_dec.get_width(),
        y4m_dec.get_height()
    );
    let decoder_impl = av_decoders::DecoderImpl::Y4m(y4m_dec);
    let mut decoder =
        match av_decoders::Decoder::from_decoder_impl(decoder_impl).context("create decoder") {
            Ok(d) => d,
            Err(e) => return abort(ffmpeg, stderr_handle, e),
        };

    let opts = DetectionOptions {
        analysis_speed: detection_speed(cfg.speed),
        detect_flashes: true,
        min_scenecut_distance: Some(cfg.min_scene_len),
        max_scenecut_distance: None,
        lookahead_distance: 5,
    };

    let results = av_scenechange::detect_scene_changes::<u8>(&mut decoder, opts, None, None, None);

    // Close the read end first, or waiting on an undrained writer hangs for good.
    drop(decoder);

    // On error ffmpeg may still be mid-write, and only a kill gets us out of the wait.
    let status = match &results {
        Ok(_) => ffmpeg.wait().context("wait for ffmpeg")?,
        Err(_) => {
            let _ = ffmpeg.kill();
            ffmpeg.wait().context("wait for ffmpeg")?
        }
    };
    let ffmpeg_stderr = stderr_handle.join().unwrap_or_default();
    let results = results.context("av-scenechange failed")?;

    // A truncated Y4M stream reaches the detector as a clean end of input.
    if !status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg during scene detection",
            status,
            &ffmpeg_stderr,
        ));
    }
    if !ffmpeg_stderr.is_empty() {
        if clean {
            bail!("ffmpeg: {}", crate::ext::tail(&ffmpeg_stderr, 5));
        }
        tracing::warn!(
            "[{stem}] ffmpeg scene detection: {}",
            crate::ext::tail(&ffmpeg_stderr, 20)
        );
    }
    Ok(results)
}

fn detection_speed(speed: SceneDetectionSpeedConfig) -> SceneDetectionSpeed {
    match speed {
        SceneDetectionSpeedConfig::Standard => SceneDetectionSpeed::Standard,
        SceneDetectionSpeedConfig::Fast => SceneDetectionSpeed::Fast,
    }
}

fn build_detection_vf(base_vf: Option<&str>, downscale_height: Option<u32>) -> Option<String> {
    match (base_vf, downscale_height) {
        (None, None) => None,
        (Some(v), None) => Some(v.to_owned()),
        (None, Some(h)) => Some(format!("scale=-2:min(ih\\,{h})")),
        (Some(v), Some(h)) => Some(format!("{v},scale=-2:min(ih\\,{h})")),
    }
}

// The tag only: a YUV conversion leaves luma alone whatever the matrix.
fn with_convertible_matrix(vf: Option<String>) -> String {
    match vf {
        Some(v) => format!("setparams=colorspace=bt709,{v}"),
        None => "setparams=colorspace=bt709".to_owned(),
    }
}

fn apply_extra_split(scenes: Vec<SceneEntry>, max_frames: usize) -> Vec<SceneEntry> {
    let mut result = Vec::new();
    let mut index = 0usize;

    for scene in scenes {
        let len = (scene.end_frame - scene.start_frame + 1) as usize;
        if len <= max_frames {
            result.push(SceneEntry {
                index,
                start_frame: scene.start_frame,
                end_frame: scene.end_frame,
            });
            index += 1;
        } else {
            let n_parts = len.div_ceil(max_frames);
            let part_size = len / n_parts;
            let long_parts = len % n_parts;
            let mut start = scene.start_frame;
            for i in 0..n_parts {
                let end = start + (part_size + usize::from(i < long_parts)) as u64 - 1;
                result.push(SceneEntry {
                    index,
                    start_frame: start,
                    end_frame: end,
                });
                index += 1;
                start = end + 1;
            }
        }
    }

    result
}

fn build_scene_entries(scene_changes: &[usize], total_frames: usize) -> Vec<SceneEntry> {
    let starts: Vec<usize> = std::iter::once(0)
        .chain(scene_changes.iter().copied().filter(|&f| f > 0))
        .collect();

    starts
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = starts
                .get(i + 1)
                .map(|&s| s - 1)
                .unwrap_or(total_frames - 1);
            SceneEntry {
                index: i,
                start_frame: start as u64,
                end_frame: end as u64,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
