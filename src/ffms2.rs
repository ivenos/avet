#![allow(non_camel_case_types, non_snake_case)]

use anyhow::{Context, Result, bail};
use std::ffi::{CStr, CString};
use std::io::Write;
use std::os::raw::{c_char, c_double, c_int, c_uint};
use std::path::Path;
use std::sync::{Once, OnceLock};

use crate::av1::{FilmGrain, GrainModel};
use crate::ext::external_bin;

const FFMS_ERROR_BUFFER_SIZE: usize = 1024;
const FFMS_SEEK_LINEAR: c_int = 0;
const FFMS_SEEK_NORMAL: c_int = 1;
const FFMS_TYPE_VIDEO: c_int = 0;
const FFMS_RESIZER_BICUBIC: c_int = 4;

// Must match FFMS2's FFMS_ErrorInfo exactly: ErrorType, SubType, BufferSize, Buffer
#[repr(C)]
struct RawErrorInfo {
    error_type: c_int,
    sub_type: c_int,
    buffer_size: c_int,
    buffer: *mut c_char,
}

#[repr(C)]
pub struct FFMS_VideoSource {
    _private: [u8; 0],
}

#[repr(C)]
pub struct FFMS_Index {
    _private: [u8; 0],
}

#[repr(C)]
pub struct FFMS_Track {
    _private: [u8; 0],
}

#[repr(C)]
pub struct FFMS_TrackTimeBase {
    pub num: i64,
    pub den: i64,
}

#[repr(C)]
pub struct FFMS_FrameInfo {
    pub pts: i64,
    pub repeat_pict: c_int,
    pub key_frame: c_int,
    pub original_pts: i64,
}

#[repr(C)]
pub struct FFMS_Frame {
    pub data: [*const u8; 4],
    pub linesize: [c_int; 4],
    pub encoded_width: c_int,
    pub encoded_height: c_int,
    pub encoded_pixel_format: c_int,
    pub scaled_width: c_int,
    pub scaled_height: c_int,
    pub converted_pixel_format: c_int,
    pub key_frame: c_int,
    pub repeat_pict: c_int,
    pub interlaced_frame: c_int,
    pub top_field_first: c_int,
    pub pict_type: c_char,
    pub color_space: c_int,
    pub color_range: c_int,
    pub color_primaries: c_int,
    pub transfer_characteristics: c_int,
    pub chroma_location: c_int,
    pub has_mastering_display_primaries: c_int,
    pub mastering_display_primaries_x: [c_double; 3],
    pub mastering_display_primaries_y: [c_double; 3],
    pub mastering_display_white_point_x: c_double,
    pub mastering_display_white_point_y: c_double,
    pub has_mastering_display_luminance: c_int,
    pub mastering_display_min_luminance: c_double,
    pub mastering_display_max_luminance: c_double,
    pub has_content_light_level: c_int,
    pub content_light_level_max: c_uint,
    pub content_light_level_average: c_uint,
    pub dolby_vision_rpu: *const u8,
    pub dolby_vision_rpu_size: c_int,
    pub hdr10_plus: *const u8,
    pub hdr10_plus_size: c_int,
}

#[repr(C)]
pub struct FFMS_VideoProperties {
    // Denominator first, in both pairs. ffms.h really is ordered that way.
    pub fps_denominator: c_int,
    pub fps_numerator: c_int,
    pub rff_denominator: c_int,
    pub rff_numerator: c_int,
    pub num_frames: c_int,
    pub sar_num: c_int,
    pub sar_den: c_int,
    pub crop_top: c_int,
    pub crop_bottom: c_int,
    pub crop_left: c_int,
    pub crop_right: c_int,
    pub top_field_first: c_int,
    pub color_space: c_int,
    pub color_range: c_int,
    pub first_time: c_double,
    pub last_time: c_double,
    pub rotation: c_int,
    pub stereo3d_type: c_int,
    pub stereo3d_flags: c_int,
    pub last_end_time: c_double,
    pub has_mastering_display_primaries: c_int,
    pub mastering_display_primaries_x: [c_double; 3],
    pub mastering_display_primaries_y: [c_double; 3],
    pub mastering_display_white_point_x: c_double,
    pub mastering_display_white_point_y: c_double,
    pub has_mastering_display_luminance: c_int,
    pub mastering_display_min_luminance: c_double,
    pub mastering_display_max_luminance: c_double,
    pub has_content_light_level: c_int,
    pub content_light_level_max: c_uint,
    pub content_light_level_average: c_uint,
    pub flip: c_int,
}

// libavutil's AVFilmGrainAOMParams, which FFMS_GetFrameFilmGrain hands out.
#[repr(C)]
struct AVFilmGrainAOMParams {
    num_y_points: c_int,
    y_points: [[u8; 2]; 14],
    chroma_scaling_from_luma: c_int,
    num_uv_points: [c_int; 2],
    uv_points: [[[u8; 2]; 10]; 2],
    scaling_shift: c_int,
    ar_coeff_lag: c_int,
    ar_coeffs_y: [i8; 24],
    ar_coeffs_uv: [[i8; 25]; 2],
    ar_coeff_shift: c_int,
    grain_scale_shift: c_int,
    uv_mult: [c_int; 2],
    uv_mult_luma: [c_int; 2],
    uv_offset: [c_int; 2],
    overlap_flag: c_int,
    limit_output_range: c_int,
}

impl AVFilmGrainAOMParams {
    /// libavutil keeps the multipliers and offsets less 128 and 256; what the bitstream leaves out reads as 0.
    fn film_grain(&self, seed: u64) -> FilmGrain {
        let lag = self.ar_coeff_lag.clamp(0, 3) as usize;
        let luma_coeffs = 2 * lag * (lag + 1);
        let count = |n: c_int, max: usize| usize::try_from(n).unwrap_or(0).min(max);
        let y_points = self.y_points[..count(self.num_y_points, 14)].to_vec();
        let coded = |coeffs: &[i8], n: usize, coded: bool| {
            let mut out = vec![0; n];
            if coded {
                out[..coeffs.len().min(n)].copy_from_slice(&coeffs[..coeffs.len().min(n)]);
            }
            out
        };
        let chroma_coded = luma_coeffs + usize::from(!y_points.is_empty());
        let chroma = |plane: usize| {
            let points = self.uv_points[plane][..count(self.num_uv_points[plane], 10)].to_vec();
            let coeffs = coded(
                &self.ar_coeffs_uv[plane][..chroma_coded],
                luma_coeffs + 1,
                !points.is_empty() || self.chroma_scaling_from_luma != 0,
            );
            let mult = if points.is_empty() {
                (0, 0, 0)
            } else {
                (
                    (self.uv_mult[plane] + 128).clamp(0, 255) as u8,
                    (self.uv_mult_luma[plane] + 128).clamp(0, 255) as u8,
                    (self.uv_offset[plane] + 256).clamp(0, 511) as u16,
                )
            };
            (points, coeffs, mult)
        };
        let (cb_points, ar_coeffs_cb, (cb_mult, cb_luma_mult, cb_offset)) = chroma(0);
        let (cr_points, ar_coeffs_cr, (cr_mult, cr_luma_mult, cr_offset)) = chroma(1);
        FilmGrain {
            seed: seed as u16,
            model: GrainModel {
                ar_coeff_lag: lag as u8,
                ar_coeff_shift: self.ar_coeff_shift as u8,
                grain_scale_shift: self.grain_scale_shift as u8,
                scaling_shift: self.scaling_shift as u8,
                chroma_scaling_from_luma: self.chroma_scaling_from_luma != 0,
                overlap: self.overlap_flag != 0,
                cb_mult,
                cb_luma_mult,
                cb_offset,
                cr_mult,
                cr_luma_mult,
                cr_offset,
                ar_coeffs_y: coded(&self.ar_coeffs_y, luma_coeffs, !y_points.is_empty()),
                y_points,
                cb_points,
                cr_points,
                ar_coeffs_cb,
                ar_coeffs_cr,
            },
        }
    }
}

type GetFrameFilmGrain =
    unsafe extern "C" fn(*mut FFMS_VideoSource, *mut u64) -> *const AVFilmGrainAOMParams;

unsafe extern "C" {
    fn dlsym(handle: *mut std::ffi::c_void, symbol: *const c_char) -> *mut std::ffi::c_void;
}

fn frame_film_grain() -> Option<GetFrameFilmGrain> {
    // By name at run time: only an FFMS2 with packaging/ffms2-export-film-grain.patch has it, and any other applies the grain itself.
    static GET: OnceLock<Option<GetFrameFilmGrain>> = OnceLock::new();
    *GET.get_or_init(|| {
        let symbol = unsafe { dlsym(std::ptr::null_mut(), c"FFMS_GetFrameFilmGrain".as_ptr()) };
        (!symbol.is_null()).then(|| unsafe {
            std::mem::transmute::<*mut std::ffi::c_void, GetFrameFilmGrain>(symbol)
        })
    })
}

/// Whether FFMS2 decodes AV1 without its film grain.
pub fn exports_film_grain() -> bool {
    frame_film_grain().is_some()
}

#[link(name = "ffms2")]
unsafe extern "C" {
    fn FFMS_Init(reserved: c_int, deprecated: c_int);
    fn FFMS_GetPixFmt(name: *const c_char) -> c_int;
    fn FFMS_ReadIndex(index_file: *const c_char, error_info: *mut RawErrorInfo) -> *mut FFMS_Index;
    fn FFMS_DestroyIndex(index: *mut FFMS_Index);
    fn FFMS_GetFirstTrackOfType(
        index: *mut FFMS_Index,
        track_type: c_int,
        error_info: *mut RawErrorInfo,
    ) -> c_int;
    fn FFMS_CreateVideoSource(
        source_file: *const c_char,
        track: c_int,
        index: *mut FFMS_Index,
        threads: c_int,
        seek_mode: c_int,
        error_info: *mut RawErrorInfo,
    ) -> *mut FFMS_VideoSource;
    fn FFMS_DestroyVideoSource(v: *mut FFMS_VideoSource);
    fn FFMS_GetVideoProperties(v: *mut FFMS_VideoSource) -> *const FFMS_VideoProperties;
    fn FFMS_SetOutputFormatV2(
        v: *mut FFMS_VideoSource,
        target_formats: *const c_int,
        width: c_int,
        height: c_int,
        resizer: c_int,
        error_info: *mut RawErrorInfo,
    ) -> c_int;
    fn FFMS_GetFrame(
        v: *mut FFMS_VideoSource,
        n: c_int,
        error_info: *mut RawErrorInfo,
    ) -> *const FFMS_Frame;
    fn FFMS_GetTrackFromVideo(v: *mut FFMS_VideoSource) -> *mut FFMS_Track;
    fn FFMS_GetNumFrames(t: *mut FFMS_Track) -> c_int;
    fn FFMS_GetFrameInfo(t: *mut FFMS_Track, frame: c_int) -> *const FFMS_FrameInfo;
    fn FFMS_GetTimeBase(t: *mut FFMS_Track) -> *const FFMS_TrackTimeBase;
}

struct ErrorInfo {
    buf: Box<[c_char; FFMS_ERROR_BUFFER_SIZE]>,
    pub raw: RawErrorInfo,
}

impl ErrorInfo {
    fn new() -> Self {
        let mut buf = Box::new([0; FFMS_ERROR_BUFFER_SIZE]);
        let raw = RawErrorInfo {
            error_type: 0,
            sub_type: 0,
            buffer_size: FFMS_ERROR_BUFFER_SIZE as c_int,
            buffer: buf.as_mut_ptr(),
        };
        ErrorInfo { buf, raw }
    }

    fn message(&self) -> String {
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(self.buf.as_ptr() as *const u8, FFMS_ERROR_BUFFER_SIZE)
        };
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).to_string()
    }
}

#[derive(Debug, Default, Clone)]
pub struct FrameHdrMetadata {
    pub dovi_rpu: Option<Vec<u8>>,
    pub hdr10plus: Option<Vec<u8>>,
}

unsafe fn side_data(ptr: *const u8, size: c_int) -> Option<Vec<u8>> {
    let len = usize::try_from(size).ok().filter(|&n| n > 0)?;
    (!ptr.is_null()).then(|| unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
}

pub fn get_pixel_format(name: &str) -> c_int {
    let Ok(cname) = CString::new(name) else {
        return -1;
    };
    unsafe { FFMS_GetPixFmt(cname.as_ptr()) }
}

/// crop=W:H:X:Y, applied in the Y4M pipe so the encoder only sees the cropped frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub w: u32,
    pub h: u32,
    pub x: u32,
    pub y: u32,
}

impl Crop {
    pub fn from_str(s: &str) -> Option<Self> {
        let s = s.trim_start_matches("crop=");
        let p: Vec<&str> = s.split(':').collect();
        if p.len() != 4 {
            return None;
        }
        Some(Crop {
            w: p[0].parse().ok()?,
            h: p[1].parse().ok()?,
            x: p[2].parse().ok()?,
            y: p[3].parse().ok()?,
        })
    }

    /// Even edges, inside the source. The single check; Y4M pointer arithmetic,
    /// half-sized chroma and FFVship's edge offsets all rely on it.
    pub fn normalized(self, src_w: u32, src_h: u32) -> Option<Self> {
        let c = Crop {
            w: self.w & !1,
            h: self.h & !1,
            x: self.x & !1,
            y: self.y & !1,
        };
        if c.w == 0 || c.h == 0 {
            return None;
        }
        if c.x.checked_add(c.w)? > src_w || c.y.checked_add(c.h)? > src_h {
            return None;
        }
        Some(c)
    }

    pub fn to_filter(self) -> String {
        format!("crop={}:{}:{}:{}", self.w, self.h, self.x, self.y)
    }

    /// Smallest rectangle containing both, so no sample's content is cut away.
    pub fn union(self, other: Self) -> Self {
        // Runs on raw cropdetect output, before `normalized` rejects anything.
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self
            .x
            .saturating_add(self.w)
            .max(other.x.saturating_add(other.w));
        let bottom = self
            .y
            .saturating_add(self.h)
            .max(other.y.saturating_add(other.h));
        Crop {
            w: right - x,
            h: bottom - y,
            x,
            y,
        }
    }
}

#[cfg(test)]
mod crop_tests;

#[derive(Debug, Clone, Copy)]
pub struct PixelFormat {
    pub pix_fmt: c_int,
    pub bit_depth: u32,
}

impl PixelFormat {
    pub fn y4m_colorspace(&self) -> &'static str {
        if self.bit_depth > 8 { "420p10" } else { "420" }
    }

    pub fn bytes_per_sample(&self) -> usize {
        if self.bit_depth > 8 { 2 } else { 1 }
    }
}

fn pixfmt_for(depth: u8) -> Option<c_int> {
    match depth {
        8 => Some(get_pixel_format("yuv420p")),
        10 => Some(get_pixel_format("yuv420p10le")),
        _ => None,
    }
}

pub fn output_depth(decoded: &PixelFormat, target_bit_depth: Option<u8>) -> u8 {
    target_bit_depth.unwrap_or(decoded.bit_depth as u8)
}

pub fn conversion_note(decoded: &PixelFormat, target_bit_depth: Option<u8>) -> Option<String> {
    let depth = output_depth(decoded, target_bit_depth);
    (u32::from(depth) != decoded.bit_depth).then(|| {
        format!(
            "bit-depth conversion: {}-bit to {depth}-bit",
            decoded.bit_depth
        )
    })
}

#[repr(C)]
struct AVComponentDescriptor {
    plane: c_int,
    step: c_int,
    offset: c_int,
    shift: c_int,
    depth: c_int,
}

// libavutil's AVPixFmtDescriptor, laid out like this since FFmpeg 5.0.
#[repr(C)]
struct AVPixFmtDescriptor {
    name: *const c_char,
    nb_components: u8,
    log2_chroma_w: u8,
    log2_chroma_h: u8,
    flags: u64,
    comp: [AVComponentDescriptor; 4],
    alias: *const c_char,
}

const AV_PIX_FMT_FLAG_BE: u64 = 1 << 0;
const AV_PIX_FMT_FLAG_PAL: u64 = 1 << 1;
const AV_PIX_FMT_FLAG_BITSTREAM: u64 = 1 << 2;
const AV_PIX_FMT_FLAG_HWACCEL: u64 = 1 << 3;
const AV_PIX_FMT_FLAG_PLANAR: u64 = 1 << 4;
const AV_PIX_FMT_FLAG_RGB: u64 = 1 << 5;
const AV_PIX_FMT_FLAG_ALPHA: u64 = 1 << 7;
const AV_PIX_FMT_FLAG_BAYER: u64 = 1 << 8;
const AV_PIX_FMT_FLAG_FLOAT: u64 = 1 << 9;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelLayout {
    pub rgb: bool,
    pub components: u8,
    pub log2_chroma_w: u8,
    pub log2_chroma_h: u8,
    pub depth: u32,
    plain_yuv: bool,
}

impl PixelLayout {
    pub fn not_yuv(&self) -> bool {
        self.rgb || self.components <= 2
    }

    pub fn is_420(&self) -> bool {
        (self.log2_chroma_w, self.log2_chroma_h) == (1, 1)
    }
}

pub fn pixel_layout_of(name: &str) -> Option<PixelLayout> {
    FFMS_INIT.call_once(|| unsafe { FFMS_Init(0, 0) });
    pixel_layout(get_pixel_format(name))
}

fn descriptor(pix_fmt: c_int) -> Option<&'static AVPixFmtDescriptor> {
    type DescGet = unsafe extern "C" fn(c_int) -> *const AVPixFmtDescriptor;
    // By name at run time: libffms2 has libavutil in the process, and no build needs FFmpeg's headers for it.
    static DESC_GET: OnceLock<Option<DescGet>> = OnceLock::new();
    let desc_get = (*DESC_GET.get_or_init(|| {
        let symbol = unsafe { dlsym(std::ptr::null_mut(), c"av_pix_fmt_desc_get".as_ptr()) };
        (!symbol.is_null())
            .then(|| unsafe { std::mem::transmute::<*mut std::ffi::c_void, DescGet>(symbol) })
    }))?;
    unsafe { desc_get(pix_fmt).as_ref() }
}

fn pixel_layout(pix_fmt: c_int) -> Option<PixelLayout> {
    let desc = descriptor(pix_fmt)?;
    let comp = &desc.comp[..usize::from(desc.nb_components.min(4))];
    let depth = comp.iter().map(|c| c.depth).max().unwrap_or(0).max(0) as u32;
    let odd = AV_PIX_FMT_FLAG_BE
        | AV_PIX_FMT_FLAG_PAL
        | AV_PIX_FMT_FLAG_BITSTREAM
        | AV_PIX_FMT_FLAG_HWACCEL
        | AV_PIX_FMT_FLAG_RGB
        | AV_PIX_FMT_FLAG_ALPHA
        | AV_PIX_FMT_FLAG_BAYER
        | AV_PIX_FMT_FLAG_FLOAT;
    let plain_yuv = desc.flags & AV_PIX_FMT_FLAG_PLANAR != 0
        && desc.flags & odd == 0
        && comp.len() == 3
        && comp.iter().enumerate().all(|(i, c)| {
            c.plane == i as c_int && c.shift == 0 && c.step == if depth > 8 { 2 } else { 1 }
        });
    Some(PixelLayout {
        rgb: desc.flags & AV_PIX_FMT_FLAG_RGB != 0,
        components: desc.nb_components,
        log2_chroma_w: desc.log2_chroma_w,
        log2_chroma_h: desc.log2_chroma_h,
        depth,
        plain_yuv,
    })
}

fn detect_pixel_format(pix_fmt: c_int) -> Result<PixelFormat> {
    if let Some(layout) = pixel_layout(pix_fmt)
        && layout.plain_yuv
        && layout.is_420()
        && matches!(layout.depth, 8 | 10)
    {
        return Ok(PixelFormat {
            pix_fmt,
            bit_depth: layout.depth,
        });
    }
    let video = match descriptor(pix_fmt)
        .filter(|d| !d.name.is_null())
        .and_then(|d| unsafe { CStr::from_ptr(d.name) }.to_str().ok())
    {
        Some(name) => format!("is {name}"),
        None => "has an unknown pixel format".to_string(),
    };
    bail!(
        "the video {video}, and avet takes 4:2:0 at 8 or 10 bits only: convert the source to yuv420p or yuv420p10le first"
    )
}

struct Index(*mut FFMS_Index);

impl Drop for Index {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { FFMS_DestroyIndex(self.0) }
        }
    }
}

static FFMS_INIT: Once = Once::new();

impl Index {
    fn read(index_path: &Path) -> Result<Self> {
        FFMS_INIT.call_once(|| unsafe { FFMS_Init(0, 0) });
        let path_str = index_path
            .to_str()
            .with_context(|| format!("non-UTF8 index path: {}", index_path.display()))?;
        let cpath = CString::new(path_str)
            .with_context(|| format!("NUL byte in index path: {}", index_path.display()))?;
        let mut ei = ErrorInfo::new();
        let ptr = unsafe { FFMS_ReadIndex(cpath.as_ptr(), &mut ei.raw) };
        if ptr.is_null() {
            bail!("FFMS_ReadIndex failed: {}", ei.message());
        }
        Ok(Index(ptr))
    }

    fn first_video_track(&mut self) -> Result<c_int> {
        let mut ei = ErrorInfo::new();
        let track = unsafe { FFMS_GetFirstTrackOfType(self.0, FFMS_TYPE_VIDEO, &mut ei.raw) };
        if track < 0 {
            bail!("no video track found: {}", ei.message());
        }
        Ok(track)
    }
}

#[derive(Clone)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub sar_num: u32,
    pub sar_den: u32,
    pub num_frames: u32,
    pub pixel_format: PixelFormat,
    pub rotated_or_mirrored: bool,
}

pub struct VideoSource {
    ptr: *mut FFMS_VideoSource,
    pub info: VideoInfo,
    pub decoded: PixelFormat,
}

// FFMS2 is not thread-safe; each worker owns its own VideoSource on its own thread.
unsafe impl Send for VideoSource {}

impl Drop for VideoSource {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { FFMS_DestroyVideoSource(self.ptr) }
        }
    }
}

#[derive(Default, Clone, Copy)]
pub struct OpenOpts {
    pub target_bit_depth: Option<u8>,
}

impl VideoSource {
    pub fn open(source_file: &Path, index_file: &Path, opts: OpenOpts) -> Result<Self> {
        Self::open_with(source_file, index_file, opts, FFMS_SEEK_NORMAL)
    }

    pub fn open_linear(source_file: &Path, index_file: &Path, opts: OpenOpts) -> Result<Self> {
        Self::open_with(source_file, index_file, opts, FFMS_SEEK_LINEAR)
    }

    fn open_with(
        source_file: &Path,
        index_file: &Path,
        opts: OpenOpts,
        seek_mode: c_int,
    ) -> Result<Self> {
        let mut idx = Index::read(index_file)?;
        let track = idx.first_video_track()?;

        let src_str = source_file
            .to_str()
            .with_context(|| format!("non-UTF8 source path: {}", source_file.display()))?;
        let csrc = CString::new(src_str)
            .with_context(|| format!("NUL byte in source path: {}", source_file.display()))?;
        let mut ei = ErrorInfo::new();
        let ptr = unsafe {
            FFMS_CreateVideoSource(csrc.as_ptr(), track, idx.0, 1, seek_mode, &mut ei.raw)
        };
        if ptr.is_null() {
            bail!("FFMS_CreateVideoSource failed: {}", ei.message());
        }

        let mut ei2 = ErrorInfo::new();
        let first_frame = unsafe { FFMS_GetFrame(ptr, 0, &mut ei2.raw) };
        if first_frame.is_null() {
            unsafe { FFMS_DestroyVideoSource(ptr) }
            bail!("FFMS_GetFrame(0) failed: {}", ei2.message());
        }
        let raw_pix_fmt = unsafe { (*first_frame).encoded_pixel_format };
        let decoded = match detect_pixel_format(raw_pix_fmt) {
            Ok(decoded) => decoded,
            Err(e) => {
                unsafe { FFMS_DestroyVideoSource(ptr) }
                return Err(e);
            }
        };
        let mut pixel_format = decoded;

        let out_w = unsafe { (*first_frame).encoded_width };
        let out_h = unsafe { (*first_frame).encoded_height };
        let resizer = FFMS_RESIZER_BICUBIC;

        let depth = output_depth(&decoded, opts.target_bit_depth);
        if depth as u32 != pixel_format.bit_depth {
            match pixfmt_for(depth) {
                Some(pf) => {
                    pixel_format = PixelFormat {
                        pix_fmt: pf,
                        bit_depth: depth as u32,
                    };
                }
                None => {
                    unsafe { FFMS_DestroyVideoSource(ptr) }
                    bail!("no pixfmt available for 4:2:0 at {depth}-bit");
                }
            }
        }

        let target_formats = [pixel_format.pix_fmt, -1i32];
        let mut ei3 = ErrorInfo::new();
        let rc = unsafe {
            FFMS_SetOutputFormatV2(
                ptr,
                target_formats.as_ptr(),
                out_w,
                out_h,
                resizer,
                &mut ei3.raw,
            )
        };
        if rc != 0 {
            unsafe { FFMS_DestroyVideoSource(ptr) }
            bail!("FFMS_SetOutputFormatV2 failed: {}", ei3.message());
        }

        let props_ptr = unsafe { FFMS_GetVideoProperties(ptr) };
        if props_ptr.is_null() {
            unsafe { FFMS_DestroyVideoSource(ptr) }
            bail!("FFMS_GetVideoProperties returned nothing");
        }
        let props = unsafe { &*props_ptr };
        let info = VideoInfo {
            width: out_w as u32,
            height: out_h as u32,
            fps_num: props.fps_numerator as u32,
            fps_den: props.fps_denominator as u32,
            sar_num: props.sar_num.max(0) as u32,
            sar_den: props.sar_den.max(1) as u32,
            num_frames: props.num_frames as u32,
            pixel_format,
            rotated_or_mirrored: props.flip != 0 || props.rotation.rem_euclid(360) != 0,
        };

        Ok(VideoSource { ptr, info, decoded })
    }

    /// Milliseconds per frame, indexed like `FFMS_GetFrame`.
    pub fn timestamps_ms(&self) -> Result<Vec<f64>> {
        let track = unsafe { FFMS_GetTrackFromVideo(self.ptr) };
        if track.is_null() {
            bail!("FFMS_GetTrackFromVideo returned no track");
        }
        let tb_ptr = unsafe { FFMS_GetTimeBase(track) };
        if tb_ptr.is_null() {
            bail!("FFMS_GetTimeBase returned nothing");
        }
        let tb = unsafe { &*tb_ptr };
        (0..unsafe { FFMS_GetNumFrames(track) })
            .map(|n| {
                let info = unsafe { FFMS_GetFrameInfo(track, n) };
                if info.is_null() {
                    bail!("FFMS_GetFrameInfo({n}) returned nothing");
                }
                Ok(unsafe { (*info).pts } as f64 * tb.num as f64 / tb.den as f64)
            })
            .collect()
    }

    /// The film grain of frames `start..=end`, which FFMS2 leaves out of the pictures.
    pub fn film_grain(&mut self, start: u64, end: u64) -> Result<Vec<Option<FilmGrain>>> {
        let get = frame_film_grain().context("this FFMS2 applies the film grain itself")?;
        let mut ei = ErrorInfo::new();
        (start..=end)
            .map(|n| {
                if unsafe { FFMS_GetFrame(self.ptr, n as c_int, &mut ei.raw) }.is_null() {
                    bail!("FFMS_GetFrame({n}) failed: {}", ei.message());
                }
                let mut seed = 0;
                let params = unsafe { get(self.ptr, &mut seed).as_ref() };
                Ok(params.map(|p| p.film_grain(seed)))
            })
            .collect()
    }

    /// div_ceil: a Y4M reader takes ceil(w/2) x ceil(h/2) from the header.
    fn chroma_geometry(
        out_w: usize,
        out_h: usize,
        crop_x: usize,
        crop_y: usize,
    ) -> (usize, usize, usize, usize) {
        (out_w.div_ceil(2), out_h.div_ceil(2), crop_x / 2, crop_y / 2)
    }

    /// FFMS2's scaled_width is the target even for an unscaled frame; only its scaler's buffer is one av_image_alloc block.
    fn holds_output(frame: &FFMS_Frame, info: &VideoInfo) -> bool {
        let format = &info.pixel_format;
        let (w, h) = (info.width as usize, info.height as usize);
        let same_layout = frame.encoded_pixel_format == format.pix_fmt
            || pixel_layout(frame.encoded_pixel_format)
                .is_some_and(|l| Some(l) == pixel_layout(format.pix_fmt));
        if same_layout && frame.encoded_width as usize == w && frame.encoded_height as usize == h {
            return true;
        }
        let (chroma_w, chroma_h, _, _) = Self::chroma_geometry(w, h, 0, 0);
        let mut next = frame.data[0] as usize;
        [(w, h), (chroma_w, chroma_h), (chroma_w, chroma_h)]
            .iter()
            .enumerate()
            .all(|(i, &(plane_w, plane_h))| {
                let line = (plane_w * format.bytes_per_sample()).next_multiple_of(4);
                let in_place = frame.data[i] as usize == next
                    && usize::try_from(frame.linesize[i]) == Ok(line);
                next = next.wrapping_add(line * plane_h);
                in_place
            })
    }

    pub fn write_y4m_range<W: Write>(
        &mut self,
        writer: &mut W,
        start: u64,
        end: u64,
        crop: Option<Crop>,
        mut hdr_metadata: Option<&mut Vec<FrameHdrMetadata>>,
    ) -> Result<()> {
        let info = &self.info;
        let cs = info.pixel_format.y4m_colorspace();
        let sar_str = if info.sar_num > 0 && info.sar_den > 0 {
            format!("{}:{}", info.sar_num, info.sar_den)
        } else {
            "0:0".to_string()
        };

        // Raw pointer arithmetic below, so a crop that does not fit reads past the buffer.
        let (out_w, out_h, crop_x, crop_y) = match crop {
            Some(c) => {
                if c.normalized(info.width, info.height) != Some(c) {
                    bail!(
                        "crop {}:{}:{}:{} does not fit source {}x{} (or has odd edges)",
                        c.w,
                        c.h,
                        c.x,
                        c.y,
                        info.width,
                        info.height
                    );
                }
                (c.w as usize, c.h as usize, c.x as usize, c.y as usize)
            }
            None => (info.width as usize, info.height as usize, 0, 0),
        };

        let header = format!(
            "YUV4MPEG2 W{out_w} H{out_h} F{}:{} Ip A{sar_str} C{cs}\n",
            info.fps_num, info.fps_den
        );
        writer
            .write_all(header.as_bytes())
            .context("write Y4M header")?;

        let bps = info.pixel_format.bytes_per_sample();

        let (chroma_out_w, chroma_out_h, chroma_cx, chroma_cy) =
            Self::chroma_geometry(out_w, out_h, crop_x, crop_y);

        let mut ei = ErrorInfo::new();
        for frame_n in start..=end {
            let frame = unsafe { FFMS_GetFrame(self.ptr, frame_n as c_int, &mut ei.raw) };
            if frame.is_null() {
                bail!("FFMS_GetFrame({frame_n}) failed: {}", ei.message());
            }
            let frame_ref = unsafe { &*frame };
            if !Self::holds_output(frame_ref, info) {
                bail!(
                    "FFMS_GetFrame({frame_n}): FFMS2 did not scale this {}x{} frame to the source's {}x{}",
                    frame_ref.encoded_width,
                    frame_ref.encoded_height,
                    info.width,
                    info.height
                );
            }
            writer.write_all(b"FRAME\n").context("write FRAME marker")?;

            if let Some(out) = hdr_metadata.as_deref_mut() {
                out.push(FrameHdrMetadata {
                    dovi_rpu: unsafe {
                        side_data(frame_ref.dolby_vision_rpu, frame_ref.dolby_vision_rpu_size)
                    },
                    hdr10plus: unsafe {
                        side_data(frame_ref.hdr10_plus, frame_ref.hdr10_plus_size)
                    },
                });
            }
            for plane_idx in 0..3usize {
                let plane_data = frame_ref.data[plane_idx];
                let linesize = frame_ref.linesize[plane_idx];

                let (plane_w, plane_h, px, py) = if plane_idx == 0 {
                    (out_w, out_h, crop_x, crop_y)
                } else {
                    (chroma_out_w, chroma_out_h, chroma_cx, chroma_cy)
                };

                let row_bytes = plane_w * bps;
                let col_off = px * bps;
                let stride = usize::try_from(linesize).unwrap_or(0);
                if plane_data.is_null() || stride < col_off + row_bytes {
                    bail!(
                        "FFMS_GetFrame({frame_n}): plane {plane_idx} has no data or a line size of {linesize}"
                    );
                }

                for row in 0..plane_h {
                    let src_row = py + row;
                    let ptr = unsafe { plane_data.add(src_row * stride + col_off) };
                    let data = unsafe { std::slice::from_raw_parts(ptr, row_bytes) };
                    writer.write_all(data).context("write frame plane")?;
                }
            }
        }

        writer.flush().context("flush Y4M")
    }
}

pub fn run_ffmsindex(source_file: &Path, index_file: &Path) -> Result<()> {
    // Scratch name: the next run would read a partial file as "reusing existing index".
    let tmp = index_file.with_extension("ffindex.part");
    let _ = std::fs::remove_file(&tmp);

    let mut cmd = std::process::Command::new(external_bin("ffmsindex"));
    cmd.arg("-f").arg(source_file).arg(&tmp);
    let timeout = crate::ext::whole_file_timeout(source_file, 3600);
    let out = crate::ext::output_with_timeout(&mut cmd, timeout, "ffmsindex")?;

    if !out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let _ = std::fs::remove_file(&tmp);
        return Err(crate::ext::tool_error(
            "ffmsindex",
            out.status,
            &format!("{stdout}{stderr}"),
        ));
    }

    std::fs::rename(&tmp, index_file)
        .with_context(|| format!("rename {} to {}", tmp.display(), index_file.display()))
}

#[cfg(test)]
mod tests;
