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
mod tests;
