use std::ffi::{CStr, CString, c_int};
use std::path::Path;
use std::ptr::{NonNull, null, null_mut};

use super::error::{Error, Result, check, out_of_memory};
use super::ffi;

fn c_path(path: &Path) -> Result<CString> {
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(not(unix))]
    let bytes = path
        .to_str()
        .ok_or_else(|| Error::Unsupported(format!("non-UTF-8 path: {}", path.display())))?
        .as_bytes();
    CString::new(bytes)
        .map_err(|_| Error::Unsupported(format!("NUL byte in path: {}", path.display())))
}

pub struct Demuxer(NonNull<ffi::AVFormatContext>);

impl Demuxer {
    pub fn open(path: &Path) -> Result<Self> {
        let name = c_path(path)?;
        let mut ctx = null_mut();
        let code = unsafe { ffi::avformat_open_input(&mut ctx, name.as_ptr(), null(), null_mut()) };
        check(code, format!("open {}", path.display()))?;
        let demuxer = Demuxer(NonNull::new(ctx).expect("an opened input has a context"));
        let code = unsafe { ffi::avformat_find_stream_info(demuxer.as_ptr(), null_mut()) };
        check(code, format!("find the streams of {}", path.display()))?;
        Ok(demuxer)
    }

    pub fn as_ptr(&self) -> *mut ffi::AVFormatContext {
        self.0.as_ptr()
    }

    fn context(&self) -> &ffi::AVFormatContext {
        unsafe { self.0.as_ref() }
    }

    pub fn stream_count(&self) -> usize {
        self.context().nb_streams as usize
    }

    pub fn stream(&self, n: usize) -> &ffi::AVStream {
        assert!(n < self.stream_count());
        unsafe { &**self.context().streams.add(n) }
    }

    pub fn parameters(&self, n: usize) -> &ffi::AVCodecParameters {
        unsafe { &*self.stream(n).codecpar }
    }

    pub fn discard(&mut self, n: usize) {
        assert!(n < self.stream_count());
        unsafe { (**self.context().streams.add(n)).discard = ffi::AVDISCARD_ALL };
    }

    pub fn format_name(&self) -> &CStr {
        unsafe { CStr::from_ptr((*self.context().iformat).name) }
    }

    pub fn is_mpeg(&self) -> bool {
        matches!(
            self.format_name().to_bytes(),
            b"mpeg" | b"mpegts" | b"mpegtsraw"
        )
    }

    pub fn has_discontinuous_timestamps(&self) -> bool {
        unsafe { (*self.context().iformat).flags & ffi::AVFMT_TS_DISCONT as c_int != 0 }
    }

    /// How far the file is read, and its size.
    pub fn progress(&self) -> Option<(u64, u64)> {
        let io = self.context().pb;
        if io.is_null() {
            return None;
        }
        let (pos, size) = unsafe { ((*io).pos, ffi::avio_size(io)) };
        Some((pos.max(0) as u64, size.max(0) as u64))
    }

    pub fn read(&mut self, packet: &mut Packet) -> Result<bool> {
        let code = unsafe { ffi::av_read_frame(self.as_ptr(), packet.as_mut()) };
        let io_error = unsafe { self.context().pb.as_ref() }.map_or(0, |io| io.error);
        has_packet(code, io_error)
    }
}

impl Drop for Demuxer {
    fn drop(&mut self) {
        let mut ctx = self.as_ptr();
        unsafe { ffi::avformat_close_input(&mut ctx) };
    }
}

/// libavformat ends the file at a failed read or goes on after it, and only its I/O context tells.
fn has_packet(code: c_int, io_error: c_int) -> Result<bool> {
    check(io_error, "read the source")?;
    if code == -libc::ENOMEM {
        check(code, "read the source")?;
    }
    Ok(code >= 0)
}

pub struct Decoder(NonNull<ffi::AVCodecContext>);

impl Decoder {
    pub fn find(parameters: &ffi::AVCodecParameters) -> Option<&'static ffi::AVCodec> {
        unsafe { ffi::avcodec_find_decoder(parameters.codec_id).as_ref() }
    }

    pub fn open(
        codec: &'static ffi::AVCodec,
        parameters: &ffi::AVCodecParameters,
        configure: impl FnOnce(&mut ffi::AVCodecContext),
    ) -> Result<Self> {
        let ctx = NonNull::new(unsafe { ffi::avcodec_alloc_context3(codec) })
            .ok_or_else(|| out_of_memory("allocate the video decoder"))?;
        let mut decoder = Decoder(ctx);
        let code = unsafe { ffi::avcodec_parameters_to_context(ctx.as_ptr(), parameters) };
        check(code, "set up the video decoder")?;
        configure(decoder.context_mut());
        let code = unsafe { ffi::avcodec_open2(ctx.as_ptr(), codec, null_mut()) };
        check(code, "open the video decoder")?;
        Ok(decoder)
    }

    pub fn context(&self) -> &ffi::AVCodecContext {
        unsafe { self.0.as_ref() }
    }

    pub fn context_mut(&mut self) -> &mut ffi::AVCodecContext {
        unsafe { self.0.as_mut() }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let mut ctx = self.0.as_ptr();
        unsafe { ffi::avcodec_free_context(&mut ctx) };
    }
}

pub struct Parser(NonNull<ffi::AVCodecParserContext>);

impl Parser {
    pub fn new(codec: ffi::AVCodecID) -> Option<Self> {
        let mut parser = NonNull::new(unsafe { ffi::av_parser_init(codec as _) })?;
        unsafe { parser.as_mut() }.flags = ffi::PARSER_FLAG_COMPLETE_FRAMES as c_int;
        Some(Parser(parser))
    }

    pub fn parse(&mut self, decoder: &mut Decoder, packet: &Packet) -> &ffi::AVCodecParserContext {
        let (mut out, mut out_size) = (null_mut(), 0);
        let p = packet.as_ref();
        unsafe {
            ffi::av_parser_parse2(
                self.0.as_ptr(),
                decoder.context_mut(),
                &mut out,
                &mut out_size,
                p.data,
                p.size,
                p.pts,
                p.dts,
                p.pos,
            );
            self.0.as_ref()
        }
    }
}

impl Drop for Parser {
    fn drop(&mut self) {
        unsafe { ffi::av_parser_close(self.0.as_ptr()) };
    }
}

pub struct BitstreamFilter {
    ctx: NonNull<ffi::AVBSFContext>,
    packet: Packet,
}

impl BitstreamFilter {
    /// None if FFmpeg was built without it.
    pub fn open(name: &CStr, parameters: &ffi::AVCodecParameters) -> Result<Option<Self>> {
        let filter = unsafe { ffi::av_bsf_get_by_name(name.as_ptr()) };
        if filter.is_null() {
            return Ok(None);
        }
        let mut ctx = null_mut();
        let code = unsafe { ffi::av_bsf_alloc(filter, &mut ctx) };
        check(code, "allocate a bitstream filter")?;
        let mut opened = BitstreamFilter {
            ctx: NonNull::new(ctx).expect("an allocated filter has a context"),
            packet: Packet::new()?,
        };
        unsafe {
            let ctx = opened.ctx.as_mut();
            check(
                ffi::avcodec_parameters_copy(ctx.par_in, parameters),
                "set up a bitstream filter",
            )?;
            check(ffi::av_bsf_init(ctx), "open a bitstream filter")?;
        }
        Ok(Some(opened))
    }

    /// None if the filter takes the packet for broken.
    pub fn filter(&mut self, packet: &Packet) -> Result<Option<&Packet>> {
        self.packet.clear();
        let ctx = self.ctx.as_ptr();
        let code = unsafe { ffi::av_packet_ref(self.packet.as_mut(), packet.as_ref()) };
        check(code, "copy a packet")?;
        let filtered = unsafe {
            ffi::av_bsf_send_packet(ctx, self.packet.as_mut()) == 0
                && ffi::av_bsf_receive_packet(ctx, self.packet.as_mut()) == 0
        };
        Ok(filtered.then_some(&self.packet))
    }
}

impl Drop for BitstreamFilter {
    fn drop(&mut self) {
        let mut ctx = self.ctx.as_ptr();
        unsafe { ffi::av_bsf_free(&mut ctx) };
    }
}

pub struct Packet(NonNull<ffi::AVPacket>);

impl Packet {
    pub fn new() -> Result<Self> {
        NonNull::new(unsafe { ffi::av_packet_alloc() })
            .map(Packet)
            .ok_or_else(|| out_of_memory("allocate a packet"))
    }

    pub fn as_ref(&self) -> &ffi::AVPacket {
        unsafe { self.0.as_ref() }
    }

    pub fn as_mut(&mut self) -> &mut ffi::AVPacket {
        unsafe { self.0.as_mut() }
    }

    pub fn has_flag(&self, flag: u32) -> bool {
        self.as_ref().flags & flag as c_int != 0
    }

    pub fn clear(&mut self) {
        unsafe { ffi::av_packet_unref(self.0.as_ptr()) };
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        let mut packet = self.0.as_ptr();
        unsafe { ffi::av_packet_free(&mut packet) };
    }
}

pub struct Picture(NonNull<ffi::AVFrame>);

impl Picture {
    pub fn new() -> Result<Self> {
        NonNull::new(unsafe { ffi::av_frame_alloc() })
            .map(Picture)
            .ok_or_else(|| out_of_memory("allocate a frame"))
    }

    pub fn as_ref(&self) -> &ffi::AVFrame {
        unsafe { self.0.as_ref() }
    }

    pub fn as_mut(&mut self) -> &mut ffi::AVFrame {
        unsafe { self.0.as_mut() }
    }

    pub fn side_data(&self, kind: ffi::AVFrameSideDataType) -> Option<&[u8]> {
        let data = unsafe { ffi::av_frame_get_side_data(self.0.as_ptr(), kind).as_ref() }?;
        (!data.data.is_null() && data.size > 0)
            .then(|| unsafe { std::slice::from_raw_parts(data.data, data.size) })
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        let mut frame = self.0.as_ptr();
        unsafe { ffi::av_frame_free(&mut frame) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::error::END_OF_FILE;
    use super::*;

    #[test]
    fn a_failed_read_is_an_error_even_where_the_demuxer_goes_on() {
        assert!(has_packet(0, 0).unwrap());
        assert!(!has_packet(END_OF_FILE, 0).unwrap());
        assert!(!has_packet(-i32::from_le_bytes(*b"INDA"), 0).unwrap());
        for errno in [libc::EIO, libc::EHOSTDOWN, libc::ENOTCONN, libc::EREMOTEIO] {
            assert!(has_packet(0, -errno).is_err());
            assert!(has_packet(END_OF_FILE, -errno).is_err());
        }
        assert!(has_packet(-libc::ENOMEM, 0).is_err());
    }
}
