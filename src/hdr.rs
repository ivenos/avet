use anyhow::{Context, Result};
use dolby_vision::rpu::ConversionMode;
use dolby_vision::rpu::dovi_rpu::DoviRpu;
use dolby_vision::rpu::extension_metadata::blocks::ExtMetadataBlock;
use serde::Deserialize;
use std::path::Path;

use crate::ffms2::{Crop, FrameHdrMetadata, Mirror};

#[derive(Debug, Default, Clone)]
pub struct HdrInfo {
    pub codec_name: String,
    pub hdr_type: String,
    pub color_primaries: Option<u32>,
    pub transfer_characteristics: Option<u32>,
    pub matrix_coefficients: Option<u32>,
    pub chroma_sample_position: Option<u32>,
    /// JPEG's siting, which AV1 cannot signal but Matroska can.
    pub chroma_center: bool,
    pub color_range: Option<u32>,
    pub not_yuv: bool,
    pub rgb: bool,
    pub content_light_level: Option<String>,
    pub mastering_display: Option<String>,
    /// Dolby Vision profile from the DOVI configuration record, when there is one.
    pub dv_profile: Option<u32>,
    pub dv_bl_compatibility: Option<u32>,
    /// From the RPU itself, for a stream without a configuration record: 0 is profile 5.
    pub dv_rpu_profile: Option<u32>,
    /// HDR10+ in the probed frames; also set under Dolby Vision, which wins `hdr_type`.
    pub hdr10plus: bool,
    pub matrix_without_swscale: bool,
}

impl HdrInfo {
    pub fn encoder_args(&self) -> Vec<String> {
        let mut args = self.color_args();
        if let Some(ref cll) = self.content_light_level {
            args.extend_from_slice(&["--content-light".into(), cll.clone()]);
        }
        if let Some(ref mdl) = self.mastering_display {
            args.extend_from_slice(&["--mastering-display".into(), mdl.clone()]);
        }
        args
    }

    fn color_args(&self) -> Vec<String> {
        // FFMS2's RGB and gray conversion: BT.470BG matrix, limited range.
        let (matrix, chroma, range) = if self.not_yuv {
            (Some(5), None, None)
        } else {
            (
                self.matrix_coefficients,
                self.chroma_sample_position,
                self.color_range,
            )
        };
        let mut args: Vec<String> = Vec::new();
        if let Some(cp) = self.color_primaries {
            args.extend_from_slice(&["--color-primaries".into(), cp.to_string()]);
        }
        if let Some(tc) = self.transfer_characteristics {
            args.extend_from_slice(&["--transfer-characteristics".into(), tc.to_string()]);
        }
        if let Some(mc) = matrix {
            args.extend_from_slice(&["--matrix-coefficients".into(), mc.to_string()]);
        }
        if let Some(csp) = chroma {
            args.extend_from_slice(&["--chroma-sample-position".into(), csp.to_string()]);
        }
        if let Some(cr) = range {
            args.extend_from_slice(&["--color-range".into(), cr.to_string()]);
        }
        args
    }

    /// Where the encoder input's chroma sits, in the names of ffmpeg's scale filter.
    pub fn chroma_loc(&self) -> &'static str {
        match (self.chroma_center, self.chroma_sample_position) {
            (true, _) => "center",
            (false, Some(2)) => "topleft",
            _ => "left",
        }
    }

    pub fn ipt_base_layer(&self) -> bool {
        self.dv_profile == Some(5)
            || self.dv_bl_compatibility == Some(0)
            || self.dv_rpu_profile == Some(0)
    }

    /// PQ only: HLG has no static metadata by design, and Dolby Vision 8.2 has an SDR base.
    pub fn missing_static_metadata(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.transfer_characteristics == Some(16) {
            if self.content_light_level.is_none() {
                missing.push("MaxCLL/MaxFALL");
            }
            if self.mastering_display.is_none() {
                missing.push("Mastering Display");
            }
        }
        missing
    }
}

// libswscale fails on these with "Impossible to convert". ycgco-re, ycgco-ro and ipt-c2 fail too, but AV1 has no code for them.
const MATRICES_WITHOUT_SWSCALE: [&str; 6] = [
    "ycgco",
    "bt2020c",
    "smpte2085",
    "chroma-derived-nc",
    "chroma-derived-c",
    "ictcp",
];

#[derive(Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    #[serde(default)]
    frames: Vec<ProbeFrame>,
}

#[derive(Deserialize, Default)]
struct ProbeStream {
    #[serde(default)]
    codec_name: String,
    #[serde(default)]
    pix_fmt: String,
    #[serde(default)]
    color_primaries: String,
    #[serde(default)]
    color_transfer: String,
    #[serde(default)]
    color_space: String,
    #[serde(default)]
    chroma_location: String,
    #[serde(default)]
    color_range: String,
    /// Where the Dolby Vision configuration record lives, unlike the frame side data.
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

#[derive(Deserialize)]
struct ProbeFrame {
    #[serde(default)]
    side_data_list: Vec<SideData>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
    color_space: Option<String>,
    color_range: Option<String>,
}

#[derive(Deserialize)]
struct SideData {
    #[serde(default)]
    side_data_type: String,
    max_content: Option<serde_json::Value>,
    max_average: Option<serde_json::Value>,
    red_x: Option<serde_json::Value>,
    red_y: Option<serde_json::Value>,
    green_x: Option<serde_json::Value>,
    green_y: Option<serde_json::Value>,
    blue_x: Option<serde_json::Value>,
    blue_y: Option<serde_json::Value>,
    white_point_x: Option<serde_json::Value>,
    white_point_y: Option<serde_json::Value>,
    min_luminance: Option<serde_json::Value>,
    max_luminance: Option<serde_json::Value>,
    dv_profile: Option<serde_json::Value>,
    dv_bl_signal_compatibility_id: Option<serde_json::Value>,
    vdr_rpu_profile: Option<serde_json::Value>,
}

pub fn detect(source_file: &Path) -> Result<HdrInfo> {
    detect_with(|interval| {
        crate::ext::ffprobe_json(
            &[
                "-v", "error",
                "-select_streams", "v:0",
                "-read_intervals", interval,
                "-show_entries", "stream=codec_name,pix_fmt,color_primaries,color_transfer,color_space,chroma_location,color_range",
                // Sections accumulate, so this does not replace the two around it.
                "-show_entries", "stream_side_data=dv_profile,dv_bl_signal_compatibility_id",
                "-show_frames",
                "-show_entries", "frame=side_data_list,color_transfer,color_primaries,color_space",
                "-print_format", "json",
            ],
            source_file,
        )
    })
    .context("HDR detection")
}

pub fn dv_in_another_stream(source_file: &Path) -> Result<bool> {
    let probe: ProbeOutput = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-select_streams",
            "v",
            "-show_entries",
            "stream=index",
            "-show_entries",
            "stream_side_data=dv_profile",
            "-print_format",
            "json",
        ],
        source_file,
    )
    .context("look for Dolby Vision on the other video streams")?;
    Ok(has_dv_after_first_stream(&probe))
}

fn has_dv_after_first_stream(probe: &ProbeOutput) -> bool {
    probe
        .streams
        .iter()
        .skip(1)
        .any(|s| s.side_data_list.iter().any(|d| d.dv_profile.is_some()))
}

pub fn refuse_changing_colors(source_file: &Path, duration_secs: f64) -> Result<()> {
    let mut frames = Vec::new();
    for share in [0.0, 0.2, 0.5, 0.8] {
        let interval = if share > 0.0 {
            format!("+{:.3}%+#24", duration_secs * share)
        } else {
            "%+#24".to_string()
        };
        let probe: Result<ProbeOutput> = crate::ext::ffprobe_json(
            &[
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-read_intervals",
                &interval,
                "-show_frames",
                "-show_entries",
                "frame=color_transfer,color_space,color_range",
                "-print_format",
                "json",
            ],
            source_file,
        );
        match probe {
            Ok(p) => frames.extend(p.frames),
            Err(e) if crate::job::is_transient(&e) => {
                return Err(e).context("read the colors of the source");
            }
            // ffprobe ends with an error on a demuxer that cannot seek.
            Err(_) => {}
        }
    }
    match color_change(&frames) {
        Some((what, from, to)) => anyhow::bail!(
            "the {what} changes inside the video, from {from} to {to}: one encode cannot carry both, so convert the source to one first"
        ),
        None => Ok(()),
    }
}

fn color_change(frames: &[ProbeFrame]) -> Option<(&'static str, String, String)> {
    let change = |value: fn(&ProbeFrame) -> Option<&str>, same: fn(&str, &str) -> bool| {
        let mut known = frames
            .iter()
            .filter_map(value)
            .filter(|v| !matches!(*v, "" | "unknown" | "reserved"));
        let first = known.next()?;
        known
            .find(|v| !same(first, v))
            .map(|v| (first.to_string(), v.to_string()))
    };
    let named = |what, found: Option<(String, String)>| found.map(|(from, to)| (what, from, to));
    named(
        "color matrix",
        change(|f| f.color_space.as_deref(), same_matrix),
    )
    .or_else(|| {
        named(
            "color range",
            change(|f| f.color_range.as_deref(), |a, b| a == b),
        )
    })
    .or_else(|| {
        named(
            "transfer",
            change(|f| f.color_transfer.as_deref(), same_transfer),
        )
    })
}

// H.273 gives BT.470BG and SMPTE 170M the same coefficients.
fn same_matrix(a: &str, b: &str) -> bool {
    let class = |m| if m == "bt470bg" { "smpte170m" } else { m };
    class(a) == class(b)
}

// H.273 defines 6, 14 and 15 as the curve of 1, and an alternative transfer SEI can name HLG on some frames only.
fn same_transfer(a: &str, b: &str) -> bool {
    let class = |t| {
        if matches!(t, "smpte170m" | "bt2020-10" | "bt2020-12" | "arib-std-b67") {
            "bt709"
        } else {
            t
        }
    };
    class(a) == class(b)
}

fn detect_with(mut probe: impl FnMut(&str) -> Result<ProbeOutput>) -> Result<HdrInfo> {
    // A source whose first HDR10+ message sits on a later frame would read as HDR10.
    let mut output = probe("%+#48")?;
    // A recording joined mid-GOP decodes nothing before its first IRAP, which can be seconds in.
    if output.frames.is_empty() {
        output = probe("%+10")?;
    }
    Ok(HdrInfo::from_probe(output))
}

impl HdrInfo {
    fn from_probe(probe: ProbeOutput) -> Self {
        let stream = probe.streams.into_iter().next().unwrap_or_default();
        let layout = crate::ffms2::pixel_layout_of(&stream.pix_fmt);
        let not_yuv = layout.is_some_and(|l| l.not_yuv());
        // FFMS2 subsamples full-width chroma between two samples, a siting AV1 has no code for.
        let full_chroma = not_yuv || layout.is_some_and(|l| l.log2_chroma_w == 0);
        // Full-height chroma it halves between two rows, which is `left` whatever the source's siting.
        let full_height = layout.is_some_and(|l| l.log2_chroma_h == 0);
        let first = probe.frames.first();
        // HLG for DVB and some cameras: the VUI says BT.2020 and an alternative transfer SEI says HLG.
        let frame_transfer = first
            .and_then(|f| f.color_transfer.clone())
            .filter(|t| t == "smpte2084" || t == "arib-std-b67");
        let from_frame = frame_transfer
            .as_ref()
            .is_some_and(|t| *t != stream.color_transfer);
        let transfer = frame_transfer.unwrap_or_else(|| stream.color_transfer.clone());
        // ffmpeg can write a Matroska Colour element that holds only the matrix and range.
        let or_frame = |stream: &str, frame: Option<&String>| match (stream, frame) {
            (_, Some(f)) if from_frame && !matches!(f.as_str(), "" | "unknown") => f.clone(),
            ("" | "unknown", Some(f)) => f.clone(),
            _ => stream.to_string(),
        };
        let primaries = or_frame(
            &stream.color_primaries,
            first.and_then(|f| f.color_primaries.as_ref()),
        );
        let matrix = or_frame(
            &stream.color_space,
            first.and_then(|f| f.color_space.as_ref()),
        );

        let mut info = HdrInfo {
            codec_name: stream.codec_name.clone(),
            color_primaries: map_color_primaries(&primaries),
            transfer_characteristics: map_transfer(&transfer),
            matrix_coefficients: map_matrix(&matrix),
            chroma_sample_position: match map_chroma(&stream.chroma_location) {
                _ if full_chroma => None,
                Some(2) if full_height => Some(1),
                csp => csp,
            },
            chroma_center: full_chroma || stream.chroma_location == "center",
            color_range: map_color_range(&stream.color_range),
            not_yuv,
            rgb: layout.is_some_and(|l| l.rgb),
            ..Default::default()
        };

        let matrices: std::collections::BTreeSet<&str> =
            std::iter::once(stream.color_space.as_str())
                .chain(probe.frames.iter().filter_map(|f| f.color_space.as_deref()))
                .filter(|m| !matches!(*m, "" | "unknown"))
                .collect();
        info.matrix_without_swscale = matrices.len() == 1
            && matrices
                .iter()
                .all(|m| MATRICES_WITHOUT_SWSCALE.contains(m));

        let side_data: Vec<_> = probe
            .frames
            .into_iter()
            .flat_map(|f| f.side_data_list)
            .collect();

        let has_side_type = |needle: &str| {
            side_data
                .iter()
                .any(|s| s.side_data_type.to_lowercase().contains(needle))
        };

        info.dv_profile = stream
            .side_data_list
            .iter()
            .find_map(|s| s.dv_profile.as_ref())
            .map(|v| val_to_i64(v) as u32);
        info.dv_bl_compatibility = stream
            .side_data_list
            .iter()
            .find_map(|s| s.dv_bl_signal_compatibility_id.as_ref())
            .map(|v| val_to_i64(v) as u32);
        info.dv_rpu_profile = side_data
            .iter()
            .find_map(|s| s.vdr_rpu_profile.as_ref())
            .map(|v| val_to_i64(v) as u32);

        info.hdr10plus = has_side_type("hdr10+");
        info.hdr_type = if info.dv_profile.is_some() || has_side_type("dolby") {
            "Dolby Vision".into()
        } else if info.hdr10plus {
            "HDR10+".into()
        } else if transfer == "smpte2084" {
            "HDR10".into()
        } else if transfer == "arib-std-b67" {
            "HLG".into()
        } else {
            "SDR".into()
        };

        for sd in &side_data {
            if info.content_light_level.is_none()
                && let (Some(mc), Some(ma)) = (&sd.max_content, &sd.max_average)
            {
                info.content_light_level = Some(format!("{},{}", val_to_i64(mc), val_to_i64(ma)));
            }
            if info.mastering_display.is_none()
                && let (
                    Some(rx),
                    Some(ry),
                    Some(gx),
                    Some(gy),
                    Some(bx),
                    Some(by),
                    Some(wpx),
                    Some(wpy),
                    Some(lmn),
                    Some(lmx),
                ) = (
                    &sd.red_x,
                    &sd.red_y,
                    &sd.green_x,
                    &sd.green_y,
                    &sd.blue_x,
                    &sd.blue_y,
                    &sd.white_point_x,
                    &sd.white_point_y,
                    &sd.min_luminance,
                    &sd.max_luminance,
                )
            {
                let (gx, gy) = (val_to_f64(gx), val_to_f64(gy));
                let (bx, by) = (val_to_f64(bx), val_to_f64(by));
                let (rx, ry) = (val_to_f64(rx), val_to_f64(ry));
                let (wpx, wpy) = (val_to_f64(wpx), val_to_f64(wpy));
                let (lmx, lmn) = (val_to_f64(lmx), val_to_f64(lmn));
                // Unrounded: the source's 1/50000 steps fall between 4-decimal ones.
                info.mastering_display = Some(format!(
                    "G({gx},{gy})B({bx},{by})R({rx},{ry})WP({wpx},{wpy})L({lmx},{lmn})"
                ));
            }
        }

        info
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct DynamicHdr {
    pub hdr10plus: bool,
    pub dolby_vision: bool,
}

impl DynamicHdr {
    pub fn any(self) -> bool {
        self.hdr10plus || self.dolby_vision
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub crop: Option<Crop>,
    pub scale: Option<(u32, u32)>,
    pub mirror: Option<Mirror>,
}

/// ST 2094-40's T.35 header up to the application identifier. `hevc.rs` strips exactly these
/// bytes, and FFMS2 hands out the payload from right after them.
pub const HDR10PLUS_T35_HEADER: [u8; 6] = [0xB5, 0x00, 0x3C, 0x00, 0x01, 0x04];

/// ITU-T T.35 messages for one frame, country code first, in the order SVT-AV1 writes them.
pub fn t35_messages(
    frame: &FrameHdrMetadata,
    carry: DynamicHdr,
    geometry: Geometry,
) -> Result<Vec<Vec<u8>>> {
    let mut messages = Vec::new();
    if carry.dolby_vision
        && let Some(rpu) = &frame.dovi_rpu
    {
        messages.push(dovi_t35(rpu, geometry)?);
    }
    if carry.hdr10plus
        && let Some(st2094_40) = &frame.hdr10plus
    {
        messages.push([&HDR10PLUS_T35_HEADER[..], st2094_40].concat());
    }
    Ok(messages)
}

#[derive(Debug)]
pub struct UnreadableRpu;

impl std::fmt::Display for UnreadableRpu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unreadable Dolby Vision RPU")
    }
}

impl std::error::Error for UnreadableRpu {}

thread_local! {
    /// Keeps the panic hook quiet while a panic is caught on purpose, once per frame.
    pub static EXPECTED_PANIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn dovi_t35(nal_payload: &[u8], geometry: Geometry) -> Result<Vec<u8>> {
    // dolby_vision 3.4 hits unreachable!() on extension block lengths FFmpeg accepts.
    EXPECTED_PANIC.set(true);
    let t35 = std::panic::catch_unwind(|| rpu_to_t35(nal_payload, geometry));
    EXPECTED_PANIC.set(false);
    t35.unwrap_or_else(|_| Err(anyhow::Error::new(UnreadableRpu)))
}

fn rpu_to_t35(nal_payload: &[u8], geometry: Geometry) -> Result<Vec<u8>> {
    let mut rpu = DoviRpu::parse_unspec62_nalu(nal_payload).context(UnreadableRpu)?;
    match rpu.dovi_profile {
        8 => {}
        7 => rpu
            .convert_with_mode(ConversionMode::To81)
            .context(UnreadableRpu)?,
        p => {
            return Err(
                anyhow::anyhow!("Dolby Vision profile {p} has no AV1 form").context(UnreadableRpu)
            );
        }
    }
    let active_area = rpu
        .vdr_dm_data
        .as_ref()
        .and_then(|dm| match dm.get_block(5) {
            Some(ExtMetadataBlock::Level5(l5)) => Some((
                l5.active_area_left_offset,
                l5.active_area_right_offset,
                l5.active_area_top_offset,
                l5.active_area_bottom_offset,
            )),
            _ => None,
        });
    if let Some(offsets) = active_area {
        let (left, right, top, bottom) = remap_active_area(offsets, geometry);
        if (left, right, top, bottom) != offsets {
            rpu.set_active_area_offsets(left, right, top, bottom)
                .context(UnreadableRpu)?;
        }
    }
    rpu.write_av1_rpu_metadata_obu_t35_complete()
        .context(UnreadableRpu)
}

fn remap_active_area(
    (left, right, top, bottom): (u16, u16, u16, u16),
    g: Geometry,
) -> (u16, u16, u16, u16) {
    let c = g.crop.unwrap_or(Crop {
        w: g.width,
        h: g.height,
        x: 0,
        y: 0,
    });
    let (out_w, out_h) = g.scale.unwrap_or((c.w, c.h));
    let fit = |offset: u16, cut: u32, kept: u32, out: u32| {
        let px = u64::from(u32::from(offset).saturating_sub(cut).min(kept));
        let kept = u64::from(kept.max(1));
        ((px * u64::from(out) + kept / 2) / kept) as u16
    };
    let (left, right, top, bottom) = (
        fit(left, c.x, c.w, out_w),
        fit(
            right,
            g.width.saturating_sub(c.x.saturating_add(c.w)),
            c.w,
            out_w,
        ),
        fit(top, c.y, c.h, out_h),
        fit(
            bottom,
            g.height.saturating_sub(c.y.saturating_add(c.h)),
            c.h,
            out_h,
        ),
    );
    match g.mirror {
        Some(Mirror::Horizontal) => (right, left, top, bottom),
        Some(Mirror::Vertical) => (left, right, bottom, top),
        None => (left, right, top, bottom),
    }
}

/// The color flags among `encoder_args` as mkvmerge options for `track`. mkvmerge takes
/// none of them from an IVF input.
pub fn mkvmerge_color_args(encoder_args: &[String], track: u32) -> Vec<String> {
    let value = |flag: &str| crate::encode::arg_value(encoder_args, flag);
    let number = |flag: &str| value(flag).and_then(|v| v.parse::<u32>().ok());

    let mut args = Vec::new();
    let mut push = |flag: &str, v: String| {
        args.push(flag.to_string());
        args.push(format!("{track}:{v}"));
    };
    let described = [
        "--color-primaries",
        "--transfer-characteristics",
        "--matrix-coefficients",
    ]
    .iter()
    .any(|f| number(f).is_some());

    if let Some(v) = number("--matrix-coefficients") {
        push("--color-matrix-coefficients", v.to_string());
    }
    if let Some(v) = number("--transfer-characteristics") {
        push("--color-transfer-characteristics", v.to_string());
    }
    if let Some(v) = number("--color-primaries") {
        push("--color-primaries", v.to_string());
    }
    // Matroska: 1 broadcast, 2 full.
    let full = number("--color-range") == Some(1);
    if described || full {
        push("--color-range", if full { "2" } else { "1" }.to_string());
    }
    // Horizontal, then vertical: 1 is co-sited, 2 is half a sample off.
    match number("--chroma-sample-position") {
        Some(1) => push("--chroma-siting", "1,2".into()),
        Some(2) => push("--chroma-siting", "1,1".into()),
        _ => {}
    }
    if let Some((max_cll, max_fall)) = value("--content-light").and_then(|v| v.split_once(',')) {
        push("--max-content-light", max_cll.trim().to_string());
        push("--max-frame-light", max_fall.trim().to_string());
    }
    if let Some(md) = value("--mastering-display").and_then(parse_mastering_display) {
        let [g, b, r, wp, l] = md;
        let n = |v: f64| {
            let s = format!("{v:.10}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        };
        push(
            "--chromaticity-coordinates",
            format!(
                "{},{},{},{},{},{}",
                n(r.0),
                n(r.1),
                n(g.0),
                n(g.1),
                n(b.0),
                n(b.1)
            ),
        );
        push(
            "--white-color-coordinates",
            format!("{},{}", n(wp.0), n(wp.1)),
        );
        push("--max-luminance", n(l.0));
        push("--min-luminance", n(l.1));
    }
    args
}

fn parse_mastering_display(s: &str) -> Option<[(f64, f64); 5]> {
    let pair = |label: &str| -> Option<(f64, f64)> {
        let rest = &s[s.find(label)? + label.len()..];
        let (a, b) = rest[..rest.find(')')?].split_once(',')?;
        Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
    };
    Some([
        pair("G(")?,
        pair("B(")?,
        pair("R(")?,
        pair("WP(")?,
        pair("L(")?,
    ])
}

fn map_color_primaries(s: &str) -> Option<u32> {
    Some(match s {
        "bt709" => 1,
        "bt470m" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "film" => 8,
        "bt2020" => 9,
        "smpte428" => 10,
        "smpte431" => 11,
        "smpte432" => 12,
        "ebu3213" => 22,
        _ => return None,
    })
}

/// libavutil's names, not the AV1 spec's: `bt470m`, `bt470bg`, `log100`, `log316`, `bt1361e`.
fn map_transfer(s: &str) -> Option<u32> {
    Some(match s {
        "bt709" => 1,
        "bt470m" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "linear" => 8,
        "log100" => 9,
        "log316" => 10,
        "iec61966-2-4" => 11,
        "bt1361e" => 12,
        "iec61966-2-1" => 13,
        "bt2020-10" => 14,
        "bt2020-12" => 15,
        "smpte2084" => 16,
        "smpte428" => 17,
        "arib-std-b67" => 18,
        _ => return None,
    })
}

fn map_matrix(s: &str) -> Option<u32> {
    Some(match s {
        "gbr" => 0,
        "bt709" => 1,
        "fcc" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "ycgco" => 8,
        "bt2020nc" => 9,
        "bt2020c" => 10,
        "smpte2085" => 11,
        "chroma-derived-nc" => 12,
        "chroma-derived-c" => 13,
        "ictcp" => 14,
        _ => return None,
    })
}

// SVT-AV1: 0=unknown, 1=vertical (left), 2=colocated (topleft); the rest has no AV1 form.
fn map_chroma(s: &str) -> Option<u32> {
    Some(match s {
        "left" => 1,
        "topleft" => 2,
        _ => return None,
    })
}

// SVT-AV1: 0=studio, its default, 1=full.
fn map_color_range(s: &str) -> Option<u32> {
    match s {
        "pc" | "full" => Some(1),
        _ => None,
    }
}

fn val_to_f64(v: &serde_json::Value) -> f64 {
    match v {
        serde_json::Value::Number(n) => n.as_f64().unwrap_or(0.0),
        serde_json::Value::String(s) => {
            if let Some((num, den)) = s.split_once('/') {
                let n: f64 = num.trim().parse().unwrap_or(0.0);
                let d: f64 = den.trim().parse().unwrap_or(1.0);
                if d != 0.0 { n / d } else { 0.0 }
            } else {
                s.parse().unwrap_or(0.0)
            }
        }
        _ => 0.0,
    }
}

fn val_to_i64(v: &serde_json::Value) -> i64 {
    match v {
        serde_json::Value::Number(n) => n.as_i64().unwrap_or(0),
        serde_json::Value::String(s) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h273_color_primaries() {
        assert_eq!(map_color_primaries("bt709"), Some(1));
        assert_eq!(map_color_primaries("bt2020"), Some(9));
        assert_eq!(map_color_primaries("smpte432"), Some(12));
        assert_eq!(map_color_primaries("ebu3213"), Some(22));
        assert_eq!(map_color_primaries("unknown"), None);
        assert_eq!(map_color_primaries(""), None);
    }

    #[test]
    fn h273_transfer() {
        assert_eq!(map_transfer("smpte2084"), Some(16));
        assert_eq!(map_transfer("arib-std-b67"), Some(18));
        assert_eq!(map_transfer("bt2020-10"), Some(14));
        assert_eq!(map_transfer("nope"), None);
    }

    #[test]
    fn h273_matrix_uses_ffprobe_shortnames() {
        assert_eq!(map_matrix("bt2020nc"), Some(9));
        assert_eq!(map_matrix("bt2020c"), Some(10));
        assert_eq!(map_matrix("ictcp"), Some(14));
    }

    #[test]
    fn static_metadata_is_asked_for_pq_only() {
        let pq = HdrInfo {
            hdr_type: "HDR10".into(),
            transfer_characteristics: Some(16),
            ..Default::default()
        };
        assert_eq!(
            pq.missing_static_metadata(),
            ["MaxCLL/MaxFALL", "Mastering Display"]
        );
        for tc in [Some(18), Some(1), None] {
            let dv = HdrInfo {
                hdr_type: "Dolby Vision".into(),
                transfer_characteristics: tc,
                ..Default::default()
            };
            assert!(dv.missing_static_metadata().is_empty(), "{tc:?}");
        }
    }

    #[test]
    fn encoder_args_only_for_set_fields() {
        let i = HdrInfo {
            color_primaries: Some(9),
            transfer_characteristics: Some(16),
            ..Default::default()
        };
        let args = i.encoder_args();
        assert_eq!(
            args,
            vec!["--color-primaries", "9", "--transfer-characteristics", "16",]
        );
    }

    #[test]
    fn rgb_and_gray_are_described_as_what_ffms2_turns_them_into() {
        let rgb = HdrInfo {
            color_primaries: Some(1),
            transfer_characteristics: Some(13),
            matrix_coefficients: Some(0),
            color_range: Some(1),
            not_yuv: true,
            ..Default::default()
        };
        assert_eq!(
            rgb.encoder_args(),
            [
                "--color-primaries",
                "1",
                "--transfer-characteristics",
                "13",
                "--matrix-coefficients",
                "5",
            ]
        );

        let probed = |pix_fmt: &str| {
            HdrInfo::from_probe(
                serde_json::from_str(&format!(r#"{{"streams": [{{"pix_fmt": "{pix_fmt}"}}]}}"#))
                    .unwrap(),
            )
        };
        for fmt in [
            "gbrp",
            "bgr0",
            "rgb24",
            "rgba64le",
            "x2rgb10le",
            "pal8",
            "gray",
            "gray10le",
            "ya8",
            "monow",
        ] {
            assert!(probed(fmt).not_yuv, "{fmt}");
        }
        for fmt in [
            "yuv420p",
            "yuvj420p",
            "yuv444p12le",
            "nv12",
            "p010le",
            "yuyv422",
            "y210le",
            "",
        ] {
            assert!(!probed(fmt).not_yuv, "{fmt}");
        }
    }

    #[test]
    fn transfer_uses_the_names_ffprobe_actually_prints() {
        // Verified against ffprobe 8.1; these five differ from the AV1 spec spelling.
        assert_eq!(map_transfer("bt470m"), Some(4));
        assert_eq!(map_transfer("bt470bg"), Some(5));
        assert_eq!(map_transfer("log100"), Some(9));
        assert_eq!(map_transfer("log316"), Some(10));
        assert_eq!(map_transfer("bt1361e"), Some(12));

        assert_eq!(map_transfer("gamma22"), None);
        assert_eq!(map_transfer("log"), None);
        assert_eq!(map_transfer("unknown"), None);
    }

    #[test]
    fn profile_5_is_known_by_its_record_and_without_one_by_its_rpu() {
        let info = |json: &str| HdrInfo::from_probe(serde_json::from_str(json).unwrap());

        // The frame side data carries the RPU but no profile number.
        let recorded = info(
            r#"{
            "streams": [{"color_transfer": "smpte2084",
                         "side_data_list": [{"side_data_type": "DOVI configuration record", "dv_profile": 5}]}],
            "frames": [{"side_data_list": [{"side_data_type": "Dolby Vision RPU Data"}]}]
        }"#,
        );
        assert_eq!(
            (recorded.dv_profile, recorded.hdr_type.as_str()),
            (Some(5), "Dolby Vision")
        );
        assert!(recorded.ipt_base_layer());

        let rpu = |profile: u32| {
            info(&format!(
                r#"{{
            "streams": [{{"color_transfer": "smpte2084"}}],
            "frames": [{{"side_data_list": [{{"side_data_type": "Dolby Vision Metadata", "vdr_rpu_profile": {profile}}}]}}]
        }}"#
            ))
        };
        assert!(rpu(0).ipt_base_layer());
        assert!(!rpu(1).ipt_base_layer());

        let av1 = |compatibility: u32| {
            info(&format!(
                r#"{{
            "streams": [{{"color_transfer": "smpte2084", "side_data_list": [{{"side_data_type": "DOVI configuration record",
                "dv_profile": 10, "dv_bl_signal_compatibility_id": {compatibility}}}]}}]
        }}"#
            ))
        };
        assert!(av1(0).ipt_base_layer());
        assert!(!av1(1).ipt_base_layer());
        assert_eq!(rpu(1).hdr_type, "Dolby Vision");

        let rgb = info(
            r#"{"streams": [{"pix_fmt": "bgr0", "color_space": "gbr", "color_range": "pc"}]}"#,
        );
        assert!(rgb.not_yuv && !rgb.encoder_args().contains(&"--color-range".to_string()));
    }

    #[test]
    fn hlg_from_the_alternative_transfer_sei_is_kept() {
        let info = HdrInfo::from_probe(serde_json::from_str(r#"{
            "streams": [{"color_transfer": "bt2020-10", "color_primaries": "bt2020", "color_space": "bt2020nc"}],
            "frames": [{"color_transfer": "arib-std-b67"}]
        }"#).unwrap());
        assert_eq!(
            (info.transfer_characteristics, info.hdr_type.as_str()),
            (Some(18), "HLG")
        );
        assert_eq!(
            (info.color_primaries, info.matrix_coefficients),
            (Some(9), Some(9))
        );

        let sdr = HdrInfo::from_probe(
            serde_json::from_str(
                r#"{
            "streams": [{"color_transfer": "bt709"}],
            "frames": [{"color_transfer": "bt470bg"}]
        }"#,
            )
            .unwrap(),
        );
        assert_eq!(
            (sdr.transfer_characteristics, sdr.hdr_type.as_str()),
            (Some(1), "SDR")
        );
    }

    #[test]
    fn primaries_and_matrix_the_stream_leaves_unknown_come_from_the_first_frame() {
        let info = |json: &str| HdrInfo::from_probe(serde_json::from_str(json).unwrap());
        let untagged = info(
            r#"{
            "streams": [{"color_space": "bt2020nc", "color_range": "tv"}],
            "frames": [{"color_primaries": "bt2020", "color_transfer": "smpte2084", "color_space": "bt2020nc"}]
        }"#,
        );
        assert_eq!(
            (
                untagged.color_primaries,
                untagged.transfer_characteristics,
                untagged.matrix_coefficients
            ),
            (Some(9), Some(16), Some(9))
        );
        assert_eq!(untagged.hdr_type, "HDR10");

        let unknown = info(
            r#"{
            "streams": [{"color_primaries": "unknown", "color_space": "unknown"}],
            "frames": [{"color_primaries": "bt2020", "color_space": "bt2020nc"}]
        }"#,
        );
        assert_eq!(
            (unknown.color_primaries, unknown.matrix_coefficients),
            (Some(9), Some(9))
        );

        let tagged = info(
            r#"{
            "streams": [{"color_primaries": "bt709", "color_space": "bt709"}],
            "frames": [{"color_primaries": "bt2020", "color_space": "bt2020nc"}]
        }"#,
        );
        assert_eq!(
            (tagged.color_primaries, tagged.matrix_coefficients),
            (Some(1), Some(1))
        );
    }

    #[test]
    fn a_pq_or_hlg_transfer_from_the_first_frame_brings_its_primaries_and_matrix() {
        let info = HdrInfo::from_probe(serde_json::from_str(r#"{
            "streams": [{"color_primaries": "bt709", "color_transfer": "bt709", "color_space": "bt709"}],
            "frames": [{"color_primaries": "bt2020", "color_transfer": "smpte2084", "color_space": "bt2020nc"}]
        }"#).unwrap());
        assert_eq!(
            (
                info.color_primaries,
                info.transfer_characteristics,
                info.matrix_coefficients
            ),
            (Some(9), Some(16), Some(9))
        );
    }

    #[test]
    fn only_one_matrix_swscale_cannot_convert_across_the_stream_and_its_frames_is_converted_around()
    {
        let refused =
            |json: &str| HdrInfo::from_probe(probe_json(json).unwrap()).matrix_without_swscale;
        for m in [
            "ycgco",
            "bt2020c",
            "smpte2085",
            "chroma-derived-nc",
            "chroma-derived-c",
            "ictcp",
        ] {
            assert!(map_matrix(m).is_some(), "{m}");
            assert!(
                refused(&format!(r#"{{"streams": [{{"color_space": "{m}"}}]}}"#)),
                "{m}"
            );
            assert!(
                refused(&format!(
                    r#"{{"streams": [{{"color_space": "unknown"}}], "frames": [{{"color_space": "{m}"}}]}}"#
                )),
                "{m}"
            );
            assert!(
                !refused(&format!(
                    r#"{{"streams": [{{"color_space": "bt709"}}], "frames": [{{"color_space": "{m}"}}]}}"#
                )),
                "{m}"
            );
            assert!(
                !refused(&format!(
                    r#"{{"streams": [{{"color_space": "{m}"}}], "frames": [{{"color_space": "bt2020nc"}}]}}"#
                )),
                "{m}"
            );
        }
        for m in [
            "bt709",
            "bt2020nc",
            "bt470bg",
            "smpte170m",
            "smpte240m",
            "fcc",
            "gbr",
            "unknown",
            "",
            "ycgco-re",
            "ycgco-ro",
            "ipt-c2",
        ] {
            assert!(
                !refused(&format!(
                    r#"{{"streams": [{{"color_space": "{m}"}}], "frames": [{{"color_space": "{m}"}}]}}"#
                )),
                "{m}"
            );
        }
    }

    fn change_in(frames: &str) -> Option<(&'static str, String, String)> {
        let probe: ProbeOutput =
            serde_json::from_str(&format!(r#"{{"frames": [{frames}]}}"#)).unwrap();
        color_change(&probe.frames)
    }

    #[test]
    fn a_matrix_range_or_transfer_that_changes_is_named_with_both_values() {
        fn found(frames: &str, what: &'static str, from: &str, to: &str) {
            assert_eq!(
                change_in(frames),
                Some((what, from.to_string(), to.to_string())),
                "{frames}"
            );
        }
        found(
            r#"{"color_space": "bt709"}, {"color_space": "smpte170m"}"#,
            "color matrix",
            "bt709",
            "smpte170m",
        );
        found(
            r#"{"color_space": "bt2020nc"}, {"color_space": "ictcp"}"#,
            "color matrix",
            "bt2020nc",
            "ictcp",
        );
        found(
            r#"{"color_range": "tv"}, {"color_range": "pc"}"#,
            "color range",
            "tv",
            "pc",
        );
        found(
            r#"{"color_transfer": "bt709"}, {"color_transfer": "smpte2084"}"#,
            "transfer",
            "bt709",
            "smpte2084",
        );
        found(
            r#"{"color_transfer": "arib-std-b67"}, {"color_transfer": "smpte2084"}"#,
            "transfer",
            "arib-std-b67",
            "smpte2084",
        );
        found(
            r#"{"color_transfer": "bt2020-10"}, {"color_transfer": "arib-std-b67"}, {"color_transfer": "iec61966-2-1"}"#,
            "transfer",
            "bt2020-10",
            "iec61966-2-1",
        );
    }

    #[test]
    fn unknown_or_empty_values_are_no_change() {
        assert_eq!(
            change_in(
                r#"{"color_space": "bt709"}, {"color_space": "unknown"}, {"color_space": ""}, {}, {"color_space": "bt709"}"#
            ),
            None
        );
        assert_eq!(
            change_in(
                r#"{"color_range": "unknown"}, {"color_range": "pc"}, {"color_range": "unknown"}"#
            ),
            None
        );
        assert_eq!(
            change_in(r#"{"color_transfer": "reserved"}, {"color_transfer": "smpte2084"}"#),
            None
        );
        assert_eq!(change_in(""), None);
    }

    #[test]
    fn hlg_named_by_an_sei_on_some_frames_and_curves_h273_calls_equal_are_no_change() {
        for base in ["bt709", "bt2020-10", "bt2020-12", "smpte170m"] {
            let frames = format!(
                r#"{{"color_transfer": "arib-std-b67"}}, {{"color_transfer": "{base}"}}, {{"color_transfer": "arib-std-b67"}}"#
            );
            assert_eq!(change_in(&frames), None, "{base}");
        }
        assert_eq!(
            change_in(r#"{"color_transfer": "bt709"}, {"color_transfer": "bt2020-10"}"#),
            None
        );
        assert_eq!(
            change_in(r#"{"color_space": "bt470bg"}, {"color_space": "smpte170m"}"#),
            None
        );
    }

    #[test]
    fn only_a_record_after_the_first_video_stream_counts_as_another_stream() {
        let record = r#""side_data_list": [{"side_data_type": "DOVI configuration record", "dv_profile": 7}]"#;
        let found = |json: String| has_dv_after_first_stream(&probe_json(&json).unwrap());
        assert!(found(format!(
            r#"{{"streams": [{{"index": 0}}, {{"index": 1, {record}}}]}}"#
        )));
        assert!(!found(format!(
            r#"{{"streams": [{{"index": 0, {record}}}, {{"index": 1}}]}}"#
        )));
        assert!(!found(format!(
            r#"{{"streams": [{{"index": 0, {record}}}]}}"#
        )));
        assert!(!found(
            r#"{"streams": [{"index": 0}, {"index": 1}]}"#.to_string()
        ));
    }

    fn probe_json(json: &str) -> Result<ProbeOutput> {
        Ok(serde_json::from_str(json).unwrap())
    }

    #[test]
    fn a_recording_that_decodes_nothing_in_its_first_packets_is_probed_again_by_time() {
        let mut asked = Vec::new();
        let info = detect_with(|interval| {
            asked.push(interval.to_string());
            probe_json(match interval {
                "%+#48" => r#"{"streams": [{"codec_name": "hevc", "color_transfer": "smpte2084"}]}"#,
                _ => r#"{
                    "streams": [{"codec_name": "hevc", "color_transfer": "smpte2084"}],
                    "frames": [{"side_data_list": [
                        {"side_data_type": "Mastering display metadata", "red_x": "34000/50000", "red_y": "16000/50000",
                         "green_x": "13250/50000", "green_y": "34500/50000", "blue_x": "7500/50000", "blue_y": "3000/50000",
                         "white_point_x": "15635/50000", "white_point_y": "16450/50000",
                         "min_luminance": "1/10000", "max_luminance": "10000000/10000"},
                        {"side_data_type": "Content light level metadata", "max_content": 1000, "max_average": 400},
                        {"side_data_type": "HDR Dynamic Metadata SMPTE2094-40 (HDR10+)"}
                    ]}]
                }"#,
            })
        })
        .unwrap();
        assert_eq!(asked, ["%+#48", "%+10"]);
        assert_eq!(info.hdr_type, "HDR10+");
        assert_eq!(info.content_light_level.as_deref(), Some("1000,400"));
        assert!(info.missing_static_metadata().is_empty());

        let mut asked = 0;
        let info = detect_with(|_| {
            asked += 1;
            probe_json(r#"{"streams": [{"color_transfer": "smpte2084"}], "frames": [{"side_data_list": []}]}"#)
        })
        .unwrap();
        assert_eq!((asked, info.hdr_type.as_str()), (1, "HDR10"));
    }

    #[test]
    fn chroma_that_ffms2_subsamples_is_described_as_centered() {
        let info = |pix_fmt: &str, location: &str| {
            HdrInfo::from_probe(serde_json::from_str(&format!(
            r#"{{"streams": [{{"pix_fmt": "{pix_fmt}", "chroma_location": "{location}"}}]}}"#
        )).unwrap())
        };

        let full = info("yuv444p10le", "left");
        assert_eq!(
            (full.chroma_loc(), full.chroma_sample_position),
            ("center", None)
        );
        assert_eq!(info("gbrp", "unspecified").chroma_loc(), "center");
        // 4:4:0 has full-width chroma as well, which the name does not say as plainly.
        assert_eq!(info("yuvj440p", "unspecified").chroma_loc(), "center");

        assert_eq!(info("yuv420p10le", "topleft").chroma_loc(), "topleft");
        assert_eq!(info("yuv420p", "unspecified").chroma_loc(), "left");
        assert_eq!(info("yuv422p", "left").chroma_loc(), "left");
        assert_eq!(info("yuv422p10le", "topleft").chroma_loc(), "left");
        assert_eq!(
            info("yuv422p10le", "topleft").chroma_sample_position,
            Some(1)
        );
        assert_eq!(info("yuvj420p", "center").chroma_loc(), "center");
    }

    fn geometry(crop: Option<Crop>, scale: Option<(u32, u32)>) -> Geometry {
        Geometry {
            width: 1920,
            height: 1080,
            crop,
            scale,
            mirror: None,
        }
    }

    use proptest::prelude::*;

    proptest! {
        #[test]
        fn active_area_never_leaves_the_picture(
            (w, h, x, y, cw, ch) in (2u32..4096, 2u32..4096).prop_flat_map(|(w, h)| {
                (Just(w), Just(h), 0..w, 0..h).prop_flat_map(|(w, h, x, y)| (Just(w), Just(h), Just(x), Just(y), 1..=w - x, 1..=h - y))
            }),
            scale in prop::option::of(0.05f64..1.0),
            offsets in (0u16..8192, 0u16..8192, 0u16..8192, 0u16..8192),
        ) {
            let crop = Crop { w: cw, h: ch, x, y };
            let out = scale.map(|f| (((cw as f64 * f) as u32).max(1), ((ch as f64 * f) as u32).max(1)));
            let g = Geometry { width: w, height: h, crop: Some(crop), scale: out, mirror: None };
            let (l, r, t, b) = remap_active_area(offsets, g);
            let (ow, oh) = out.unwrap_or((cw, ch));
            prop_assert!(u32::from(l) <= ow && u32::from(r) <= ow && u32::from(t) <= oh && u32::from(b) <= oh);

            let untouched = Geometry { width: w, height: h, crop: None, scale: None, mirror: None };
            let clamp = |v: u16, max: u32| v.min(max as u16);
            prop_assert_eq!(remap_active_area(offsets, untouched), (clamp(offsets.0, w), clamp(offsets.1, w), clamp(offsets.2, h), clamp(offsets.3, h)));
        }

        #[test]
        fn mastering_display_values_survive_the_round_trip(
            v in prop::collection::vec(0.0f64..1.0, 8),
            max in 1.0f64..10000.0,
            min in 0.0f64..1.0,
        ) {
            let s = format!("G({},{})B({},{})R({},{})WP({},{})L({max},{min})", v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7]);
            let parsed = parse_mastering_display(&s).unwrap();
            prop_assert_eq!(parsed, [(v[0], v[1]), (v[2], v[3]), (v[4], v[5]), (v[6], v[7]), (max, min)]);
        }
    }

    #[test]
    fn active_area_follows_crop_and_scale() {
        let bars = (0, 0, 140, 140);
        assert_eq!(remap_active_area(bars, geometry(None, None)), bars);

        let exact = Crop {
            w: 1920,
            h: 800,
            x: 0,
            y: 140,
        };
        assert_eq!(
            remap_active_area(bars, geometry(Some(exact), None)),
            (0, 0, 0, 0)
        );

        let partial = Crop {
            w: 1920,
            h: 1000,
            x: 0,
            y: 40,
        };
        assert_eq!(
            remap_active_area(bars, geometry(Some(partial), None)),
            (0, 0, 100, 100)
        );

        assert_eq!(
            remap_active_area(bars, geometry(None, Some((1280, 720)))),
            (0, 0, 93, 93)
        );
        assert_eq!(
            remap_active_area(bars, geometry(Some(partial), Some((960, 500)))),
            (0, 0, 50, 50)
        );
    }

    #[test]
    fn active_area_is_mirrored_with_the_picture_after_the_crop() {
        let offsets = (10, 30, 140, 100);
        let crop = Crop {
            w: 1910,
            h: 1000,
            x: 0,
            y: 40,
        };
        let mirrored = |mirror| Geometry {
            mirror: Some(mirror),
            ..geometry(Some(crop), None)
        };
        assert_eq!(
            remap_active_area(offsets, geometry(Some(crop), None)),
            (10, 20, 100, 60)
        );
        assert_eq!(
            remap_active_area(offsets, mirrored(Mirror::Horizontal)),
            (20, 10, 100, 60)
        );
        assert_eq!(
            remap_active_area(offsets, mirrored(Mirror::Vertical)),
            (10, 20, 60, 100)
        );
        let uncropped = Geometry {
            mirror: Some(Mirror::Horizontal),
            ..geometry(None, None)
        };
        assert_eq!(remap_active_area(offsets, uncropped), (30, 10, 140, 100));
    }

    fn ffms2_rpu(offsets: (u16, u16, u16, u16)) -> Vec<u8> {
        use dolby_vision::rpu::generate::GenerateConfig;
        let mut rpu = DoviRpu::profile81_config(&GenerateConfig {
            length: 1,
            ..Default::default()
        })
        .unwrap();
        rpu.set_active_area_offsets(offsets.0, offsets.1, offsets.2, offsets.3)
            .unwrap();
        // FFMS2 drops the two NAL header bytes and keeps emulation prevention.
        rpu.write_hevc_unspec62_nalu().unwrap()[2..].to_vec()
    }

    fn l5(t35: &[u8]) -> (u16, u16, u16, u16) {
        let rpu = DoviRpu::parse_itu_t35_dovi_metadata_obu(t35).unwrap();
        match rpu.vdr_dm_data.unwrap().get_block(5) {
            Some(ExtMetadataBlock::Level5(b)) => (
                b.active_area_left_offset,
                b.active_area_right_offset,
                b.active_area_top_offset,
                b.active_area_bottom_offset,
            ),
            _ => panic!("no L5 block"),
        }
    }

    #[test]
    fn t35_messages_wrap_both_kinds_and_skip_what_is_not_carried() {
        let frame = FrameHdrMetadata {
            dovi_rpu: Some(ffms2_rpu((0, 0, 140, 140))),
            hdr10plus: Some(vec![0x01, 0x40, 0x00]),
        };
        let both = DynamicHdr {
            hdr10plus: true,
            dolby_vision: true,
        };
        let crop = Crop {
            w: 1920,
            h: 800,
            x: 0,
            y: 140,
        };

        let messages = t35_messages(&frame, both, geometry(Some(crop), None)).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0][..3], [0xB5, 0x00, 0x3B]);
        assert_eq!(l5(&messages[0]), (0, 0, 0, 0));
        assert_eq!(
            messages[1],
            [0xB5, 0x00, 0x3C, 0x00, 0x01, 0x04, 0x01, 0x40, 0x00]
        );

        let uncropped = t35_messages(&frame, both, geometry(None, None)).unwrap();
        assert_eq!(l5(&uncropped[0]), (0, 0, 140, 140));

        let hdr10plus_only = DynamicHdr {
            hdr10plus: true,
            dolby_vision: false,
        };
        let messages = t35_messages(&frame, hdr10plus_only, geometry(None, None)).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0][2], 0x3C);
    }

    #[test]
    fn an_rpu_the_parser_rejects_or_panics_on_is_marked_unreadable() {
        let dv = DynamicHdr {
            hdr10plus: false,
            dolby_vision: true,
        };
        let unreadable = |rpu: Vec<u8>| {
            let frame = FrameHdrMetadata {
                dovi_rpu: Some(rpu),
                hdr10plus: None,
            };
            t35_messages(&frame, dv, geometry(None, None))
                .unwrap_err()
                .downcast_ref::<UnreadableRpu>()
                .is_some()
        };

        let mut bad_crc = ffms2_rpu((0, 0, 140, 140));
        let mid = bad_crc.len() / 2;
        bad_crc[mid] ^= 0x10;
        assert!(unreadable(bad_crc));

        let l10_len6: String = [
            "19080908406136506f003ff801ffc00fffd0000008000006800000400000340000030200000301c95980000d7a8959be",
            "7f3ac7095991328000004000000302000003000200000300070d8890c06182978c23814500000300698f96bfffc00000",
            "0300000300000300180803e03854c0100a0000030000a0050024180fa000040fa00640c04120070a3c82103e02003851",
            "ec1081f0100142c04400001ff00010193c823980",
        ].concat();
        let bytes = (0..l10_len6.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&l10_len6[i..i + 2], 16).unwrap());
        assert!(unreadable(bytes.collect()));
    }

    #[test]
    fn color_flags_become_mkvmerge_options() {
        let args: Vec<String> = [
            "--crf",
            "30",
            "--color-primaries",
            "9",
            "--transfer-characteristics",
            "16",
            "--matrix-coefficients",
            "9",
            "--chroma-sample-position",
            "2",
            "--content-light",
            "1000,400",
            "--mastering-display",
            "G(0.2650,0.6900)B(0.1500,0.0600)R(0.6800,0.3200)WP(0.3127,0.3290)L(1000.0000,0.0050)",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        assert_eq!(
            mkvmerge_color_args(&args, 0),
            [
                "--color-matrix-coefficients",
                "0:9",
                "--color-transfer-characteristics",
                "0:16",
                "--color-primaries",
                "0:9",
                "--color-range",
                "0:1",
                "--chroma-siting",
                "0:1,1",
                "--max-content-light",
                "0:1000",
                "--max-frame-light",
                "0:400",
                "--chromaticity-coordinates",
                "0:0.68,0.32,0.265,0.69,0.15,0.06",
                "--white-color-coordinates",
                "0:0.3127,0.329",
                "--max-luminance",
                "0:1000",
                "--min-luminance",
                "0:0.005",
            ]
        );

        let full = ["--color-primaries", "1", "--color-range", "1"].map(String::from);
        assert!(
            mkvmerge_color_args(&full, 0)
                .windows(2)
                .any(|w| w == ["--color-range", "0:2"])
        );
        assert!(mkvmerge_color_args(&["--crf".to_string(), "30".to_string()], 0).is_empty());

        let untagged_full = ["--color-range", "1"].map(String::from);
        assert_eq!(
            mkvmerge_color_args(&untagged_full, 0),
            ["--color-range", "0:2"]
        );
        assert!(mkvmerge_color_args(&["--color-range", "0"].map(String::from), 0).is_empty());
    }

    #[test]
    fn a_float32_luminance_reaches_mkvmerge_short_of_the_19_decimals_it_misreads() {
        let float32 = [
            "--mastering-display",
            "G(0.265,0.69)B(0.15,0.06)R(0.68,0.32)WP(0.3127,0.329)L(1000,0.00009999999747378462)",
        ]
        .map(String::from);
        let args = mkvmerge_color_args(&float32, 0);
        assert!(
            args.windows(2)
                .any(|w| w == ["--min-luminance", "0:0.0001"]),
            "{args:?}"
        );
    }

    #[test]
    fn val_to_f64_parses_rational() {
        let v = serde_json::Value::String("50000/10000".into());
        assert_eq!(val_to_f64(&v), 5.0);
        let v = serde_json::Value::String("not-a-number".into());
        assert_eq!(val_to_f64(&v), 0.0);
    }
}
