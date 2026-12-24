use anyhow::{Context, Result};
use av_scenechange::{DetectionOptions, DetectionResults, SceneDetectionSpeed, av_decoders};
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::config::{SceneDetectionConfig, SceneDetectionSpeedConfig};
use crate::ext::external_bin;
use crate::hdr::HdrInfo;
use crate::resume::SceneEntry;
use crate::source::Crop;

// FFmpeg n9.1 decodes H.264 through Vulkan with errors that carry over into the following frames.
const VULKAN_VIDEO_CODECS: [&str; 3] = ["hevc", "av1", "vp9"];
// Mesa's Intel driver returns broken AV1 frames without an error (25.2.8, UHD Graphics 770).
const INTEL_VIDEO_CODECS: [&str; 2] = ["hevc", "vp9"];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuFrames {
    pub crop: Option<Crop>,
    pub scale: Option<(u32, u32)>,
    pub bit_depth: u32,
}

#[derive(Debug, Clone, PartialEq)]
struct VulkanDevice {
    index: usize,
    name: String,
}

impl VulkanDevice {
    fn decodes(&self, codec: &str) -> bool {
        !self.name.starts_with("Intel") || INTEL_VIDEO_CODECS.contains(&codec)
    }
}

pub fn detect(
    source_file: &Path,
    cfg: &SceneDetectionConfig,
    vf_filter: Option<&str>,
    gpu: Option<GpuFrames>,
    fps: f64,
    stem: &str,
) -> Result<(Vec<SceneEntry>, String)> {
    let hdr = crate::hdr::detect(source_file)?;
    let on_cpu = || {
        let mut cmd = cpu_command(source_file, vf_filter, cfg.downscale_height);
        run(&mut cmd, cfg, stem)
    };
    let (results, decoder_errors) = match gpu
        .filter(|_| gpu_decodes(&hdr))
        .and_then(|g| Some((g, vulkan_device()?)))
        .filter(|(_, device)| device.decodes(&hdr.codec_name))
    {
        Some((frames, device)) => {
            tracing::info!("[{stem}] scene detection decodes on {}", device.name);
            let mut cmd = gpu_command(source_file, &frames, &device, cfg.downscale_height);
            match run(&mut cmd, cfg, stem) {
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

    let scenes = match cfg.effective_extra_split_frames(fps) {
        Some(max) => apply_extra_split(scenes, max),
        None => scenes,
    };
    Ok((scenes, decoder_errors))
}

fn gpu_decodes(hdr: &HdrInfo) -> bool {
    VULKAN_VIDEO_CODECS.contains(&hdr.codec_name.as_str())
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
) -> Command {
    let vf = build_detection_vf(vf_filter, downscale_height);
    let mut cmd = Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error"])
        .args(crate::ext::WITHOUT_FILM_GRAIN)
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
    // Mesa's Intel driver offers video decoding only with this flag.
    cmd.env("ANV_DEBUG", "video-decode")
        .args(["-hide_banner", "-loglevel", "error"])
        .args(["-init_hw_device", &format!("vulkan=vk:{}", device.index)])
        .args(["-hwaccel", "vulkan", "-hwaccel_device", "vk"])
        .args(["-hwaccel_output_format", "vulkan"])
        .args(crate::ext::WITHOUT_FILM_GRAIN)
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
        // scale_vulkan alters the picture even at the same size, and without a size it scales back to the uncropped frame.
        frames
            .scale
            .or(frames.crop.map(|c| (c.w, c.h)))
            .map(|(w, h)| format!("scale_vulkan=w={w}:h={h}")),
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
    stem: &str,
) -> Result<(DetectionResults, String)> {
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
    if !status.success() || crate::ext::lost_the_input(&ffmpeg_stderr) {
        return Err(crate::ext::tool_error(
            "ffmpeg during scene detection",
            status,
            &ffmpeg_stderr,
        ));
    }
    Ok((results, ffmpeg_stderr))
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
