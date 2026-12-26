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
        if let Some(status) = exited {
            let error = crate::ext::tool_error("ffmpeg for scene detection", status, &stderr);
            if crate::job::is_transient(&error) {
                return Err(error);
            }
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
mod tests {
    use super::*;

    #[test]
    fn build_entries_single_chunk() {
        let entries = build_scene_entries(&[0], 100);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].start_frame, 0);
        assert_eq!(entries[0].end_frame, 99);
    }

    #[test]
    fn an_unreachable_source_is_retried() {
        let mut ffmpeg = Command::new("sh");
        ffmpeg.args([
            "-c",
            "echo 'Error opening input: Host is down' >&2; exit 146",
        ]);
        let error = run(&mut ffmpeg, &SceneDetectionConfig::default(), "film")
            .err()
            .unwrap();
        assert!(crate::job::is_transient(&error), "{error:#}");
    }

    #[test]
    fn a_single_frame_is_one_chunk() {
        let entries = build_scene_entries(&[], 1);
        assert_eq!(
            (entries.len(), entries[0].start_frame, entries[0].end_frame),
            (1, 0, 0)
        );
    }

    #[test]
    fn build_entries_two_chunks() {
        let entries = build_scene_entries(&[0, 50], 100);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].start_frame, 0);
        assert_eq!(entries[0].end_frame, 49);
        assert_eq!(entries[1].start_frame, 50);
        assert_eq!(entries[1].end_frame, 99);
    }

    #[test]
    fn build_entries_indices_sequential() {
        let entries = build_scene_entries(&[0, 24, 48, 72], 100);
        for (i, e) in entries.iter().enumerate() {
            assert_eq!(e.index, i);
        }
    }

    #[test]
    fn each_speed_setting_selects_its_own_detector() {
        assert_eq!(
            detection_speed(SceneDetectionSpeedConfig::Standard),
            SceneDetectionSpeed::Standard
        );
        assert_eq!(
            detection_speed(SceneDetectionSpeedConfig::Fast),
            SceneDetectionSpeed::Fast
        );
    }

    #[test]
    fn detection_vf_none_no_downscale() {
        assert_eq!(build_detection_vf(None, None), None);
    }

    #[test]
    fn detection_vf_base_only() {
        assert_eq!(
            build_detection_vf(Some("crop=1920:800:0:140"), None),
            Some("crop=1920:800:0:140".into())
        );
    }

    #[test]
    fn detection_vf_downscale_only() {
        assert_eq!(
            build_detection_vf(None, Some(720)),
            Some("scale=-2:min(ih\\,720)".into())
        );
    }

    #[test]
    fn detection_vf_combined() {
        assert_eq!(
            build_detection_vf(Some("crop=1920:800:0:140"), Some(720)),
            Some("crop=1920:800:0:140,scale=-2:min(ih\\,720)".into())
        );
    }

    #[test]
    fn extra_split_no_split_needed() {
        let scenes = build_scene_entries(&[0, 100], 200);
        let result = apply_extra_split(scenes, 240);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].end_frame, 99);
        assert_eq!(result[1].start_frame, 100);
    }

    #[test]
    fn extra_split_exact_boundary() {
        let scenes = build_scene_entries(&[0], 240);
        let result = apply_extra_split(scenes, 240);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].end_frame, 239);
    }

    #[test]
    fn extra_split_one_over() {
        let scenes = build_scene_entries(&[0], 241);
        let result = apply_extra_split(scenes, 240);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].frame_count(), 121);
        assert_eq!(result[1].frame_count(), 120);
        assert_eq!(result[1].end_frame, 240);
    }

    #[test]
    fn extra_split_triple() {
        let scenes = build_scene_entries(&[0], 720);
        let result = apply_extra_split(scenes, 240);
        assert_eq!(result.len(), 3);
        assert_eq!(result[2].end_frame, 719);
        for e in &result {
            assert!(e.frame_count() <= 240);
        }
    }

    #[test]
    fn no_part_exceeds_the_maximum_when_the_scene_does_not_divide_evenly() {
        for (len, max) in [
            (239usize, 24usize),
            (1439, 240),
            (14399, 240),
            (172799, 240),
        ] {
            let result = apply_extra_split(build_scene_entries(&[0], len), max);
            for e in &result {
                assert!(
                    e.frame_count() <= max as u64,
                    "len {len} max {max}: {}",
                    e.frame_count()
                );
            }
            assert_eq!(result[0].start_frame, 0);
            assert_eq!(result.last().unwrap().end_frame, len as u64 - 1);
            for pair in result.windows(2) {
                assert_eq!(pair[1].start_frame, pair[0].end_frame + 1);
            }
        }
    }

    #[test]
    fn extra_split_reindexes() {
        let scenes = build_scene_entries(&[0, 50], 200);
        let mut long = scenes;
        long[1].end_frame = 800;
        let result = apply_extra_split(long, 100);
        for (i, e) in result.iter().enumerate() {
            assert_eq!(e.index, i);
        }
    }

    const LISTING: &str = "\
[Vulkan @ 0x55d1c8a6f2c0] Using device extension \"VK_KHR_video_queue\"
[Vulkan @ 0x55d1c8a6f2c0] GPU listing:
[Vulkan @ 0x55d1c8a6f2c0]     0: llvmpipe (LLVM 19.1.1, 256 bits) (software) (0x0)
[Vulkan @ 0x55d1c8a6f2c0]     1: AMD Radeon RX 7800 XT (RADV NAVI32) (discrete) (0x747e)
[Vulkan @ 0x55d1c8a6f2c0]     2: NVIDIA GeForce RTX 5060 Ti (discrete) (0x2d04)
[Vulkan @ 0x55d1c8a6f2c0] Device 0 selected: llvmpipe (LLVM 19.1.1, 256 bits) (software) (0x0)
";

    #[test]
    fn the_first_hardware_device_is_taken_by_its_index_in_the_listing() {
        assert_eq!(
            first_hardware_device(LISTING, false),
            Some(VulkanDevice {
                index: 1,
                name: "AMD Radeon RX 7800 XT (RADV NAVI32)".into()
            })
        );
    }

    #[test]
    fn a_software_device_counts_only_when_the_suites_allow_it() {
        let only_software = LISTING.replace("(discrete)", "(software)");
        assert_eq!(first_hardware_device(&only_software, false), None);
        assert_eq!(
            first_hardware_device(&only_software, true).map(|d| d.index),
            Some(0)
        );
    }

    #[test]
    fn no_listing_means_no_device() {
        assert_eq!(
            first_hardware_device("Failed to load libvulkan: libvulkan.so.1", false),
            None
        );
        assert_eq!(
            first_hardware_device(
                "[Vulkan @ 0x1] Device 0 selected: NVIDIA GeForce RTX 5060 Ti (discrete) (0x2d04)",
                false
            ),
            None
        );
    }

    fn main10() -> GpuFrames {
        GpuFrames {
            crop: None,
            scale: None,
            bit_depth: 10,
        }
    }

    fn codec(name: &str) -> HdrInfo {
        HdrInfo {
            codec_name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_gpu_takes_hevc_av1_and_vp9() {
        for name in ["hevc", "av1", "vp9"] {
            assert!(gpu_decodes(&codec(name)), "{name}");
        }
    }

    #[test]
    fn h264_stays_on_the_cpu_because_ffmpeg_decodes_it_with_errors_through_vulkan() {
        assert!(!gpu_decodes(&codec("h264")));
    }

    fn device(name: &str) -> VulkanDevice {
        VulkanDevice {
            index: 0,
            name: name.into(),
        }
    }

    #[test]
    fn av1_stays_on_the_cpu_on_intel_because_the_gpu_returns_broken_frames() {
        for name in [
            "Intel(R) Graphics (RPL-S)",
            "Intel(R) Arc(tm) A380 Graphics",
        ] {
            assert!(!device(name).decodes("av1"), "{name}");
            assert!(device(name).decodes("hevc"), "{name}");
            assert!(device(name).decodes("vp9"), "{name}");
        }
        for name in [
            "NVIDIA GeForce RTX 5060 Ti",
            "AMD Radeon RX 7800 XT (RADV NAVI32)",
        ] {
            assert!(device(name).decodes("av1"), "{name}");
        }
    }

    #[test]
    fn the_gpu_command_turns_on_video_decoding_in_the_intel_driver() {
        let cmd = gpu_command(
            Path::new("/input/a.mkv"),
            &main10(),
            &device("Intel(R) Graphics (RPL-S)"),
            None,
        );
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "ANV_DEBUG" && v == Some("video-decode".as_ref()))
        );
    }

    #[test]
    fn other_sources_stay_on_the_cpu() {
        for name in ["mpeg2video", "vc1", "ffv1", "prores"] {
            assert!(!gpu_decodes(&codec(name)), "{name}");
        }
    }

    #[test]
    fn the_gpu_filter_crops_and_scales_like_the_cpu_filter() {
        let frames = main10();
        let crop = Some(Crop {
            w: 3840,
            h: 1606,
            x: 0,
            y: 276,
        });
        assert_eq!(
            build_gpu_vf(
                &GpuFrames {
                    crop,
                    scale: Some((1920, 804)),
                    ..frames
                },
                None
            ),
            "crop=3840:1606:0:276,scale_vulkan=w=1920:h=804,hwdownload,format=p010le"
        );
    }

    #[test]
    fn a_crop_without_scale_keeps_the_size_of_the_crop_on_the_gpu() {
        let crop = Some(Crop {
            w: 3840,
            h: 1606,
            x: 0,
            y: 276,
        });
        let frames = GpuFrames { crop, ..main10() };
        assert_eq!(
            build_gpu_vf(&frames, None),
            "crop=3840:1606:0:276,scale_vulkan=w=3840:h=1606,hwdownload,format=p010le"
        );
        assert_eq!(
            build_gpu_vf(&frames, Some(540)),
            "crop=3840:1606:0:276,scale_vulkan=w=3840:h=1606,scale_vulkan=w=-2:h=min(ih\\,540),hwdownload,format=p010le"
        );
    }

    #[test]
    fn without_crop_and_scale_the_gpu_frames_are_only_downloaded() {
        let frames = main10();
        assert_eq!(build_gpu_vf(&frames, None), "hwdownload,format=p010le");
        assert_eq!(
            build_gpu_vf(
                &GpuFrames {
                    bit_depth: 8,
                    ..frames
                },
                None
            ),
            "hwdownload,format=nv12"
        );
        assert_eq!(
            build_gpu_vf(&frames, Some(540)),
            "scale_vulkan=w=-2:h=min(ih\\,540),hwdownload,format=p010le"
        );
    }

    fn y4m_from_sh(frames: usize, exit: u8) -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(format!(
            "echo '[hevc @ 0x1] Could not find ref with POC -42' >&2
        printf 'YUV4MPEG2 W64 H64 F25:1 Ip A1:1 C420jpeg\\n'
        for i in $(seq {frames}); do printf 'FRAME\\n'; head -c 6144 /dev/zero; done
        exit {exit}"
        ));
        cmd
    }

    #[test]
    fn decoder_errors_with_a_clean_exit_keep_the_decoded_frames() {
        let (results, errors) = run(&mut y4m_from_sh(30, 0), &Default::default(), "t").unwrap();
        assert_eq!(results.frame_count, 30);
        assert!(
            errors.contains("Could not find ref with POC -42"),
            "{errors}"
        );
    }

    #[test]
    fn a_decode_that_stops_with_an_error_is_not_kept() {
        let err = run(&mut y4m_from_sh(30, 1), &Default::default(), "t").unwrap_err();
        assert!(format!("{err:#}").contains("Could not find ref"), "{err:#}");
    }

    #[test]
    fn the_gpu_command_decodes_on_the_chosen_device() {
        let frames = main10();
        let device = VulkanDevice {
            index: 2,
            name: "NVIDIA GeForce RTX 5060 Ti".into(),
        };
        let cmd = gpu_command(Path::new("/input/a.mkv"), &frames, &device, None);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let joined = args.join(" ");
        assert!(joined.contains("-init_hw_device vulkan=vk:2 -hwaccel vulkan -hwaccel_device vk -hwaccel_output_format vulkan"), "{joined}");
        assert!(
            joined.ends_with("-pix_fmt yuv420p -fps_mode passthrough -f yuv4mpegpipe pipe:1"),
            "{joined}"
        );
    }
}
