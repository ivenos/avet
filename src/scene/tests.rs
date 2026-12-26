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
