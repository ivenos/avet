use std::ptr::null_mut;

use super::av::Picture;
use super::error::{Result, check};
use super::ffi;
use super::format::PixelFormat;
use super::scale;

pub struct Frame<'a> {
    decoded: &'a Picture,
    converted: Option<&'a Picture>,
}

#[derive(Debug, Clone, Copy)]
pub struct Plane<'a> {
    /// From the first byte of the first row to the last visible one of the last row.
    pub data: &'a [u8],
    /// Bytes from one row to the next.
    pub stride: usize,
}

/// The parameters of AV1's film grain, named and scaled as in libavutil's `AVFilmGrainAOMParams`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilmGrain {
    pub seed: u64,
    pub y_points: Vec<[u8; 2]>,
    pub chroma_scaling_from_luma: bool,
    /// Cb, then Cr, as in every pair here.
    pub uv_points: [Vec<[u8; 2]>; 2],
    pub scaling_shift: i32,
    pub ar_coeff_lag: i32,
    pub ar_coeffs_y: [i8; 24],
    pub ar_coeffs_uv: [[i8; 25]; 2],
    pub ar_coeff_shift: i32,
    pub grain_scale_shift: i32,
    pub uv_mult: [i32; 2],
    pub uv_mult_luma: [i32; 2],
    pub uv_offset: [i32; 2],
    pub overlap: bool,
    pub limit_output_range: bool,
}

impl<'a> Frame<'a> {
    pub fn new(decoded: &'a Picture, converted: Option<&'a Picture>) -> Self {
        Frame { decoded, converted }
    }

    fn picture(&self) -> &'a Picture {
        self.converted.unwrap_or(self.decoded)
    }

    pub fn width(&self) -> u32 {
        self.picture().as_ref().width as u32
    }

    pub fn height(&self) -> u32 {
        self.picture().as_ref().height as u32
    }

    pub fn format(&self) -> PixelFormat {
        PixelFormat(self.picture().as_ref().format)
    }

    pub fn plane(&self, n: usize) -> Option<Plane<'a>> {
        let (data, stride) = scale::plane(self.picture(), n)?;
        Some(Plane { data, stride })
    }

    /// The Dolby Vision metadata of the frame, as in the bitstream without the NAL unit header.
    pub fn dolby_vision_rpu(&self) -> Option<&'a [u8]> {
        self.decoded.side_data(ffi::AV_FRAME_DATA_DOVI_RPU_BUFFER)
    }

    /// The HDR10+ metadata of the frame as an ITU-T T.35 payload, from the application version on.
    pub fn hdr10_plus(&self) -> Result<Option<Vec<u8>>> {
        let Some(data) = self.decoded.side_data(ffi::AV_FRAME_DATA_DYNAMIC_HDR_PLUS) else {
            return Ok(None);
        };
        let (mut out, mut size) = (null_mut(), 0);
        let code =
            unsafe { ffi::av_dynamic_hdr_plus_to_t35(data.as_ptr().cast(), &mut out, &mut size) };
        check(code, "write the HDR10+ metadata")?;
        let payload = unsafe { std::slice::from_raw_parts(out, size) }.to_vec();
        unsafe { ffi::av_free(out.cast()) };
        Ok(Some(payload))
    }

    pub fn film_grain(&self) -> Option<FilmGrain> {
        let data = self
            .decoded
            .side_data(ffi::AV_FRAME_DATA_FILM_GRAIN_PARAMS)?;
        if data.len() < size_of::<ffi::AVFilmGrainParams>() {
            return None;
        }
        let params = unsafe { &*data.as_ptr().cast::<ffi::AVFilmGrainParams>() };
        if params.type_ != ffi::AV_FILM_GRAIN_PARAMS_AV1 {
            return None;
        }
        let p = unsafe { &params.codec.aom };
        let points = |points: &[[u8; 2]], n: i32| {
            points[..usize::try_from(n).unwrap_or(0).min(points.len())].to_vec()
        };
        Some(FilmGrain {
            seed: params.seed,
            y_points: points(&p.y_points, p.num_y_points),
            chroma_scaling_from_luma: p.chroma_scaling_from_luma != 0,
            uv_points: [0, 1].map(|c| points(&p.uv_points[c], p.num_uv_points[c])),
            scaling_shift: p.scaling_shift,
            ar_coeff_lag: p.ar_coeff_lag,
            ar_coeffs_y: p.ar_coeffs_y,
            ar_coeffs_uv: p.ar_coeffs_uv,
            ar_coeff_shift: p.ar_coeff_shift,
            grain_scale_shift: p.grain_scale_shift,
            uv_mult: p.uv_mult,
            uv_mult_luma: p.uv_mult_luma,
            uv_offset: p.uv_offset,
            overlap: p.overlap_flag != 0,
            limit_output_range: p.limit_output_range != 0,
        })
    }
}
