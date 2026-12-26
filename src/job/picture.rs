use anyhow::Result;
use std::path::Path;

use crate::config::Config;
use crate::encode;
use crate::source::Crop;

/// Players and FFVship guess the colors of an untagged picture from its height, BT.709 above 650 lines.
pub(super) fn untagged_hd_colors(
    hdr_args: &[String],
    source_height: u32,
    output_height: u32,
) -> Vec<String> {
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
pub(super) fn compute_output_params(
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
pub(super) enum SourceGrain {
    Absent,
    /// From a table per chunk, in place of the profile's film grain.
    Carried,
    /// In the picture, where the encoder takes it like the grain of any other source.
    Applied,
}

pub(super) fn source_film_grain(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_is_normalized_before_anything_downstream_sees_it() {
        // Unrounded, the metric tool and the encoder compared frames a line apart.
        let (scale, crop, vf) = compute_output_params(
            1920,
            1080,
            None,
            Some("crop=1920:801:0:141"),
            None,
            None,
            "t",
        );
        let crop = crop.expect("crop should survive normalization");
        assert_eq!((crop.w, crop.h, crop.x, crop.y), (1920, 800, 0, 140));
        assert_eq!(vf.as_deref(), Some("crop=1920:800:0:140"));
        assert_eq!(scale, None);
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
        assert_eq!(untagged_hd_colors(&[], 720, 536), all);
        assert_eq!(untagged_hd_colors(&[], 1080, 480), all);
        assert!(untagged_hd_colors(&[], 1080, 800).is_empty());
        assert!(untagged_hd_colors(&[], 576, 432).is_empty());
        assert_eq!(untagged_hd_colors(&[], 651, 650), all);
        assert!(untagged_hd_colors(&[], 650, 480).is_empty());
        assert!(untagged_hd_colors(&[], 1080, 651).is_empty());
        let matrix = ["--matrix-coefficients".to_string(), "5".to_string()];
        assert!(untagged_hd_colors(&matrix, 1080, 480).is_empty());
        let primaries = ["--color-primaries".to_string(), "9".to_string()];
        assert_eq!(untagged_hd_colors(&primaries, 1080, 480), all[2..]);
    }

    #[test]
    fn an_odd_frame_size_loses_its_last_column_and_row_up_front() {
        let (scale, crop, vf) = compute_output_params(321, 181, None, None, None, None, "t");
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
            compute_output_params(320, 180, None, None, None, None, "t").1,
            None
        );
    }

    #[test]
    fn crop_larger_than_the_source_is_dropped() {
        let (_, crop, vf) = compute_output_params(
            1280,
            720,
            None,
            Some("crop=1920:800:0:140"),
            None,
            None,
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
            None,
            Some("crop=1920:800:0:140"),
            Some(540),
            None,
            "t",
        );
        assert_eq!(crop.map(|c| (c.w, c.h)), Some((1920, 800)));
        assert_eq!(scale, Some((960, 400)));
        assert_eq!(vf.as_deref(), Some("crop=1920:800:0:140,scale=960:400"));

        let tff = Some(crate::interlace::FieldOrder::Tff);
        let (_, _, vf) = compute_output_params(
            720,
            576,
            None,
            Some("crop=704:576:8:0"),
            Some(288),
            tff,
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
                None,
                Some(&format!("crop=720:{h}:0:{y}")),
                None,
                deinterlace,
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
    fn scale_above_the_source_height_is_not_an_upscale() {
        let (scale, _, vf) = compute_output_params(1280, 720, None, None, Some(1080), None, "t");
        assert_eq!(scale, None);
        assert_eq!(vf, None);
    }

    #[test]
    fn a_scale_reaches_the_target_height_exactly() {
        assert_eq!(fit_scale(3800, 2140, None, 1080), Some((1918, 1080)));
        assert_eq!(fit_scale(1420, 804, None, 480), Some((848, 480)));
        assert_eq!(fit_scale(240, 138, None, 88), Some((152, 88)));
        assert_eq!(fit_scale(1920, 1080, None, 721), Some((1280, 720)));
        for h in (66..=4320).step_by(2) {
            assert_eq!(
                fit_scale(h * 16 / 9, h, None, 64).map(|s| s.1),
                Some(64),
                "height {h}"
            );
        }
    }

    #[test]
    fn a_picture_wider_than_16_9_fills_the_width_of_the_format() {
        assert_eq!(fit_scale(3840, 1600, None, 1080), Some((1920, 800)));
        assert_eq!(fit_scale(3840, 2076, None, 1080), Some((1920, 1038)));
        assert_eq!(fit_scale(3840, 2156, None, 1080), Some((1920, 1078)));
        assert_eq!(fit_scale(3840, 1600, None, 720), Some((1280, 534)));
        assert_eq!(fit_scale(2048, 858, None, 1080), Some((1920, 804)));
        assert_eq!(fit_scale(2560, 1080, None, 1080), Some((1920, 810)));
        assert_eq!(fit_scale(1920, 800, None, 1080), None);
        assert_eq!(fit_scale(3840, 4, None, 64), Some((114, 2)));
    }

    #[test]
    fn a_picture_of_16_9_or_narrower_keeps_the_size_its_height_gives_it() {
        for th in (64..2160).step_by(2) {
            assert_eq!(
                fit_scale(3840, 2160, None, th).map(|s| s.1),
                Some(th),
                "target {th}"
            );
        }
        assert_eq!(fit_scale(160, 90, None, 64), Some((114, 64)));
        assert_eq!(fit_scale(2880, 2160, None, 1080), Some((1440, 1080)));
        assert_eq!(fit_scale(720, 576, Some((64, 45)), 480), Some((600, 480)));
        assert_eq!(fit_scale(3840, 2160, None, 2160), None);
    }

    #[test]
    fn an_anamorphic_picture_counts_the_width_a_player_shows() {
        assert_eq!(fit_scale(720, 432, Some((64, 45)), 360), Some((450, 270)));
        assert_eq!(fit_scale(1440, 800, Some((4, 3)), 720), Some((960, 534)));
        assert_eq!(fit_scale(1440, 800, Some((4, 3)), 1080), None);
        assert_eq!(fit_scale(1440, 800, Some((0, 1)), 720), Some((1280, 712)));
    }

    #[test]
    fn scene_detection_brings_a_frame_of_another_size_to_the_source_size_before_cropping() {
        let (_, _, vf) =
            compute_output_params(640, 360, None, Some("crop=640:272:0:44"), None, None, "t");
        assert_eq!(vf.as_deref(), Some("crop=640:272:0:44"));
    }
}
