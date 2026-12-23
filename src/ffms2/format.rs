use std::ffi::{CStr, CString};

use super::ffi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFormat(pub ffi::AVPixelFormat);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelLayout {
    pub rgb: bool,
    pub components: u8,
    pub log2_chroma_w: u8,
    pub log2_chroma_h: u8,
    /// Bits of the deepest component.
    pub depth: u32,
    /// Y, U and V in a plane each, in whole bytes of the machine's order, and nothing else.
    pub plain_yuv: bool,
}

impl PixelFormat {
    pub fn from_name(name: &str) -> Option<Self> {
        let name = CString::new(name).ok()?;
        let format = unsafe { ffi::av_get_pix_fmt(name.as_ptr()) };
        (format != ffi::AV_PIX_FMT_NONE).then_some(PixelFormat(format))
    }

    pub fn name(self) -> Option<&'static str> {
        let name = self.descriptor()?.name;
        (!name.is_null())
            .then(|| unsafe { CStr::from_ptr(name) }.to_str().ok())
            .flatten()
    }

    pub fn descriptor(self) -> Option<&'static ffi::AVPixFmtDescriptor> {
        unsafe { ffi::av_pix_fmt_desc_get(self.0).as_ref() }
    }

    pub fn layout(self) -> Option<PixelLayout> {
        let desc = self.descriptor()?;
        let has = |flag: u32| desc.flags & u64::from(flag) != 0;
        let comp = &desc.comp[..usize::from(desc.nb_components.min(4))];
        let depth = comp.iter().map(|c| c.depth).max().unwrap_or(0).max(0) as u32;
        let odd = [
            ffi::AV_PIX_FMT_FLAG_BE,
            ffi::AV_PIX_FMT_FLAG_PAL,
            ffi::AV_PIX_FMT_FLAG_BITSTREAM,
            ffi::AV_PIX_FMT_FLAG_HWACCEL,
            ffi::AV_PIX_FMT_FLAG_RGB,
            ffi::AV_PIX_FMT_FLAG_ALPHA,
            ffi::AV_PIX_FMT_FLAG_BAYER,
            ffi::AV_PIX_FMT_FLAG_FLOAT,
        ];
        let bytes = if depth > 8 { 2 } else { 1 };
        Some(PixelLayout {
            rgb: has(ffi::AV_PIX_FMT_FLAG_RGB),
            components: desc.nb_components,
            log2_chroma_w: desc.log2_chroma_w,
            log2_chroma_h: desc.log2_chroma_h,
            depth,
            plain_yuv: has(ffi::AV_PIX_FMT_FLAG_PLANAR)
                && !odd.into_iter().any(has)
                && comp.len() == 3
                && (0..)
                    .zip(comp)
                    .all(|(i, c)| c.plane == i && c.shift == 0 && c.step == bytes),
        })
    }

    /// FFmpeg's deprecated `yuvj` formats as the format they are and the full range they imply.
    pub fn without_range(self) -> (Self, Option<ffi::AVColorRange>) {
        let plain = match self.0 {
            ffi::AV_PIX_FMT_YUVJ420P => ffi::AV_PIX_FMT_YUV420P,
            ffi::AV_PIX_FMT_YUVJ422P => ffi::AV_PIX_FMT_YUV422P,
            ffi::AV_PIX_FMT_YUVJ444P => ffi::AV_PIX_FMT_YUV444P,
            ffi::AV_PIX_FMT_YUVJ411P => ffi::AV_PIX_FMT_YUV411P,
            ffi::AV_PIX_FMT_YUVJ440P => ffi::AV_PIX_FMT_YUV440P,
            _ => return (self, None),
        };
        (PixelFormat(plain), Some(ffi::AVCOL_RANGE_JPEG))
    }

    pub fn is_yuv(self) -> bool {
        self.0 != ffi::AV_PIX_FMT_PAL8 && self.layout().is_some_and(|l| !l.rgb && l.components >= 3)
    }
}
