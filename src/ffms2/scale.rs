use std::ffi::c_int;
use std::ptr::{NonNull, null_mut};

use super::av::Picture;
use super::error::{Error, Result, check, out_of_memory};
use super::ffi;
use super::format::PixelFormat;

/// What a picture is converted from. A stream can change it from one frame to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Input {
    format: PixelFormat,
    width: c_int,
    height: c_int,
    matrix: ffi::AVColorSpace,
    range: ffi::AVColorRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    pub format: PixelFormat,
    pub width: c_int,
    pub height: c_int,
}

pub struct Scaler {
    context: NonNull<ffi::SwsContext>,
    input: Input,
    output: Output,
    picture: Picture,
}

impl Input {
    fn of(frame: &ffi::AVFrame) -> Self {
        let (format, range) = PixelFormat(frame.format).without_range();
        Input {
            format,
            width: frame.width,
            height: frame.height,
            matrix: frame.colorspace,
            range: range.unwrap_or(frame.color_range),
        }
    }
}

impl Output {
    pub fn is_met_by(&self, frame: &ffi::AVFrame) -> bool {
        let input = Input::of(frame);
        let (format, range) = self.format.without_range();
        input.format == format
            && range.is_none_or(|r| r == input.range)
            && (input.width, input.height) == (self.width, self.height)
    }
}

impl Scaler {
    pub fn new(frame: &ffi::AVFrame, output: Output) -> Result<Self> {
        let input = Input::of(frame);
        let (format, output_range) = output.format.without_range();
        let (matrix, range) = match (input.format.is_yuv(), format.is_yuv()) {
            (true, false) => (ffi::AVCOL_SPC_RGB, ffi::AVCOL_RANGE_JPEG),
            (false, true) => (ffi::AVCOL_SPC_BT470BG, ffi::AVCOL_RANGE_MPEG),
            _ => (input.matrix, output_range.unwrap_or(input.range)),
        };
        let is_full = |range, format: PixelFormat| match range {
            ffi::AVCOL_RANGE_UNSPECIFIED => c_int::from(!format.is_yuv()),
            range => c_int::from(range == ffi::AVCOL_RANGE_JPEG),
        };

        let context = NonNull::new(unsafe { ffi::sws_alloc_context() })
            .ok_or_else(|| out_of_memory("allocate the scaler"))?;
        let mut picture = Picture::new()?;
        let p = picture.as_mut();
        (p.format, p.width, p.height) = (output.format.0, output.width, output.height);
        let code = unsafe { ffi::av_frame_get_buffer(p, 0) };
        check(code, "allocate the converted frame")?;
        let scaler = Scaler {
            context,
            input,
            output,
            picture,
        };

        let quality = ffi::SWS_BICUBIC
            | ffi::SWS_FULL_CHR_H_INT
            | ffi::SWS_FULL_CHR_H_INP
            | ffi::SWS_ACCURATE_RND;
        for (option, value) in [
            (c"sws_flags", quality as i64),
            (c"srcw", input.width.into()),
            (c"srch", input.height.into()),
            (c"dstw", output.width.into()),
            (c"dsth", output.height.into()),
            (c"src_range", is_full(input.range, input.format).into()),
            (c"dst_range", is_full(range, format).into()),
            (c"src_format", input.format.0.into()),
            (c"dst_format", format.0.into()),
        ] {
            let code =
                unsafe { ffi::av_opt_set_int(context.as_ptr().cast(), option.as_ptr(), value, 0) };
            check(code, "set up the scaler")?;
        }
        unsafe {
            // Fails for formats without a matrix, which need none.
            ffi::sws_setColorspaceDetails(
                context.as_ptr(),
                ffi::sws_getCoefficients(input.matrix as c_int),
                is_full(input.range, input.format),
                ffi::sws_getCoefficients(matrix as c_int),
                is_full(range, format),
                0,
                1 << 16,
                1 << 16,
            );
            let code = ffi::sws_init_context(context.as_ptr(), null_mut(), null_mut());
            check(code, "set up the scaler")?;
        }
        Ok(scaler)
    }

    pub fn fits(&self, frame: &ffi::AVFrame, output: Output) -> bool {
        self.input == Input::of(frame) && self.output == output
    }

    pub fn scale(&mut self, frame: &ffi::AVFrame) -> Result<()> {
        let out = self.picture.as_mut();
        let code = unsafe {
            ffi::sws_scale(
                self.context.as_ptr(),
                frame.data.as_ptr().cast(),
                frame.linesize.as_ptr(),
                0,
                frame.height,
                out.data.as_ptr(),
                out.linesize.as_ptr(),
            )
        };
        check(code, "convert the frame")?;
        Ok(())
    }

    pub fn picture(&self) -> &Picture {
        &self.picture
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        unsafe { ffi::sws_freeContext(self.context.as_ptr()) };
    }
}

pub fn ensure_convertible(from: PixelFormat, to: PixelFormat) -> Result<()> {
    let supported =
        unsafe { ffi::sws_isSupportedInput(from.0) > 0 && ffi::sws_isSupportedOutput(to.0) > 0 };
    if supported {
        return Ok(());
    }
    let name = |f: PixelFormat| f.name().unwrap_or("an unknown pixel format");
    Err(Error::Unsupported(format!(
        "FFmpeg can't convert {} to {}",
        name(from),
        name(to)
    )))
}

/// The bytes of one plane of a picture and the bytes from one row to the next.
pub fn plane(picture: &Picture, n: usize) -> Option<(&[u8], usize)> {
    let frame = picture.as_ref();
    let desc = PixelFormat(frame.format).descriptor()?;
    let start = *frame.data.get(n)?;
    if start.is_null() {
        return None;
    }
    let row = unsafe { ffi::av_image_get_linesize(frame.format, frame.width, n as c_int) };
    let shift = if matches!(n, 1 | 2) {
        desc.log2_chroma_h
    } else {
        0
    };
    let rows = usize::try_from(frame.height).ok()?.div_ceil(1 << shift);
    let row = usize::try_from(row).ok().filter(|&r| r > 0)?;
    let stride = usize::try_from(frame.linesize[n])
        .ok()
        .filter(|&s| s >= row)?;
    let len = stride * rows.checked_sub(1)? + row;
    Some((unsafe { std::slice::from_raw_parts(start, len) }, stride))
}
