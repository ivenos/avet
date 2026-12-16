use super::*;

#[test]
fn build_entries_single_chunk() {
    let entries = build_scene_entries(&[0], 100);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].start_frame, 0);
    assert_eq!(entries[0].end_frame, 99);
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
fn the_matrix_is_retagged_before_any_other_filter() {
    assert_eq!(with_convertible_matrix(None), "setparams=colorspace=bt709");
    assert_eq!(
        with_convertible_matrix(Some("crop=1920:800:0:140".into())),
        "setparams=colorspace=bt709,crop=1920:800:0:140"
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

fn hevc_main10() -> (HdrInfo, GpuFrames) {
    (
        HdrInfo {
            codec_name: "hevc".into(),
            ..Default::default()
        },
        GpuFrames {
            crop: None,
            scale: None,
            subsampling: PixelSubsampling::Yuv420,
            bit_depth: 10,
        },
    )
}

#[test]
fn the_gpu_takes_8_and_10_bit_420_hevc_av1_and_vp9() {
    let (hdr, frames) = hevc_main10();
    assert!(gpu_decodes(&hdr, &frames));
    for codec in ["av1", "vp9"] {
        let hdr = HdrInfo {
            codec_name: codec.into(),
            ..hdr.clone()
        };
        assert!(
            gpu_decodes(
                &hdr,
                &GpuFrames {
                    bit_depth: 8,
                    ..frames
                }
            ),
            "{codec}"
        );
    }
}

#[test]
fn h264_stays_on_the_cpu_because_ffmpeg_decodes_it_with_errors_through_vulkan() {
    let (hdr, frames) = hevc_main10();
    let h264 = HdrInfo {
        codec_name: "h264".into(),
        ..hdr
    };
    for bit_depth in [8, 10] {
        assert!(!gpu_decodes(
            &h264,
            &GpuFrames {
                bit_depth,
                ..frames
            }
        ));
    }
}

#[test]
fn other_sources_stay_on_the_cpu() {
    let (hdr, frames) = hevc_main10();
    for codec in ["mpeg2video", "vc1", "ffv1", "prores"] {
        let hdr = HdrInfo {
            codec_name: codec.into(),
            ..hdr.clone()
        };
        assert!(!gpu_decodes(&hdr, &frames), "{codec}");
    }
    let gray = HdrInfo {
        not_yuv: true,
        ..hdr.clone()
    };
    assert!(!gpu_decodes(&gray, &frames));
    let odd_matrix = HdrInfo {
        matrix_without_swscale: true,
        ..hdr.clone()
    };
    assert!(!gpu_decodes(&odd_matrix, &frames));
    for subsampling in [PixelSubsampling::Yuv422, PixelSubsampling::Yuv444] {
        assert!(!gpu_decodes(
            &hdr,
            &GpuFrames {
                subsampling,
                ..frames
            }
        ));
    }
    assert!(!gpu_decodes(
        &hdr,
        &GpuFrames {
            bit_depth: 12,
            ..frames
        }
    ));
}

#[test]
fn the_gpu_filter_crops_and_scales_like_the_cpu_filter() {
    let (_, frames) = hevc_main10();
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
    assert_eq!(
        build_gpu_vf(&GpuFrames { crop, ..frames }, Some(540)),
        "crop=3840:1606:0:276,scale_vulkan,scale_vulkan=w=-2:h=min(ih\\,540),hwdownload,format=p010le"
    );
    assert_eq!(
        build_gpu_vf(
            &GpuFrames {
                bit_depth: 8,
                ..frames
            },
            None
        ),
        "scale_vulkan,hwdownload,format=nv12"
    );
}

#[test]
fn the_gpu_command_decodes_on_the_chosen_device() {
    let (_, frames) = hevc_main10();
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
    let input = args.iter().position(|a| a == "-i").unwrap();
    let cropping = args.iter().position(|a| a == "-apply_cropping").unwrap();
    assert!(cropping < input, "{joined}");
    assert!(
        joined.ends_with("-pix_fmt yuv420p -fps_mode passthrough -f yuv4mpegpipe pipe:1"),
        "{joined}"
    );
}
