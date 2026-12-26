use std::ffi::c_int;
use std::path::{Path, PathBuf};

use super::av::{Decoder, Demuxer, Packet, Picture};
use super::error::{END_OF_FILE, Error, Result};
use super::ffi;
use super::format::PixelFormat;
use super::frame::Frame;
use super::index::Index;
use super::scale::{Output, Scaler, ensure_convertible};
use super::track::Track;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GrainMode {
    #[default]
    Apply,
    /// The picture has none, and [`Frame::film_grain`] returns its parameters.
    Export,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub threads: u16,
    pub grain: GrainMode,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            threads: 1,
            grain: GrainMode::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Properties {
    pub frame_count: usize,
    /// The average over the whole file, as the common rate it is closest to, if there is one.
    pub frame_rate: (i32, i32),
    /// 0 by anything if neither the video nor the container states it.
    pub sample_aspect_ratio: (i32, i32),
    /// Clockwise degrees to turn the frames by before they are shown.
    pub rotation: i32,
    pub flip: Flip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flip {
    None,
    Horizontal,
    Vertical,
}

/// Packets a demuxer may return after a seek before one that is known, such as the end of a frame.
const UNKNOWN_PACKETS: usize = 100;

const SEEKS_BEFORE_REOPENING: usize = 4;

/// More than the packets of any file.
const PLACES: i64 = 1 << 32;

/// Decodes every packet with the number of the seek and its place in decoding order for a timestamp,
/// so each frame that comes out states which one it is.
pub struct VideoSource {
    source: PathBuf,
    demuxer: Demuxer,
    decoder: Decoder,
    stream: usize,
    track: Track,
    seek_by_position: bool,
    packet: Packet,
    /// `packet` has not been decoded yet.
    packet_waits: bool,
    /// The place of the packet that is decoded next.
    next: usize,
    /// The HEVC decoder can return a frame from before the last one.
    seeks: i64,
    /// The place decoding started at after the last seek.
    started_at: usize,
    /// The frame asked for last and its entry.
    decoded: Picture,
    shown: Option<usize>,
    /// The frame after it, if the decoder left out frames in between.
    ahead: Picture,
    ahead_entry: Option<usize>,
    output: Option<Output>,
    scaler: Option<Scaler>,
    properties: Properties,
}

// Everything FFmpeg allocated belongs to this source alone, and none of it is bound to a thread.
unsafe impl Send for VideoSource {}

impl VideoSource {
    pub fn open(source: &Path, index: &Index, options: Options) -> Result<Self> {
        let stream = index.first_video_track().ok_or_else(|| {
            Error::Unsupported("the file has no video track with frames in it".to_string())
        })?;
        let track = index.tracks[stream].clone();
        if !index.belongs_to(source)? {
            return Err(Error::IndexMismatch);
        }

        let demuxer = open_demuxer(source, stream)?;
        let decoder = open_decoder(&demuxer, stream, &track, options)?;
        let mut video = VideoSource {
            source: source.to_path_buf(),
            seek_by_position: demuxer.is_mpeg(),
            properties: Properties {
                frame_count: track.shown.len(),
                frame_rate: (0, 1),
                sample_aspect_ratio: (0, 1),
                rotation: 0,
                flip: Flip::None,
            },
            demuxer,
            decoder,
            stream,
            track,
            packet: Packet::new()?,
            packet_waits: false,
            next: 0,
            seeks: 0,
            started_at: 0,
            decoded: Picture::new()?,
            shown: None,
            ahead: Picture::new()?,
            ahead_entry: None,
            output: None,
            scaler: None,
        };
        // Some decoders know their parameters only after the first frame.
        video.ahead_entry = video.decode_next()?;
        if video.ahead_entry.is_none() {
            return Err(Error::Unsupported(
                "the decoder returned nothing for the first frame".to_string(),
            ));
        }
        video.read_properties()?;
        Ok(video)
    }

    pub fn properties(&self) -> &Properties {
        &self.properties
    }

    pub fn timestamps_ms(&self) -> impl ExactSizeIterator<Item = f64> + '_ {
        let (num, den) = self.track.time_base;
        self.track
            .shown
            .iter()
            .map(move |&i| self.track.entries[i].pts as f64 * num as f64 / den as f64)
    }

    pub fn has_field_packets(&self) -> bool {
        self.track.entries.iter().any(|e| e.second_field)
    }

    /// The place of each frame's packet in decoding order, and the number of packets.
    pub fn decode_positions(&self) -> (Vec<usize>, usize) {
        let entries = &self.track.entries;
        let shown = self.track.shown.iter();
        (
            shown.map(|&i| entries[i].decode_position).collect(),
            entries.len(),
        )
    }

    pub fn set_output(&mut self, format: PixelFormat, width: u32, height: u32) -> Result<()> {
        let size = |n: u32| {
            c_int::try_from(n)
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| Error::OutOfRange(format!("{width}x{height} is no frame size")))
        };
        let output = Output {
            format,
            width: size(width)?,
            height: size(height)?,
        };
        let picture = shown_picture(self.shown, &self.decoded, &self.ahead);
        ensure_convertible(PixelFormat(picture.as_ref().format), format)?;
        self.output = Some(output);
        Ok(())
    }

    /// Decodes frame `n`, counted from 0 in the order the frames are shown.
    pub fn frame(&mut self, n: usize) -> Result<Frame<'_>> {
        let entry = *self.track.shown.get(n).ok_or_else(|| {
            Error::OutOfRange(format!(
                "there is no frame {n}, the video has {}",
                self.track.shown.len()
            ))
        })?;
        self.decode_entry(entry)?;
        if self.shown.is_none() && self.ahead_entry.is_none() {
            return Err(Error::Unsupported(format!(
                "the decoder returned nothing for frame {n}"
            )));
        }

        let picture = shown_picture(self.shown, &self.decoded, &self.ahead);
        let converted = match self.output {
            Some(output) if !output.is_met_by(picture.as_ref()) => {
                let frame = picture.as_ref();
                if !self.scaler.as_ref().is_some_and(|s| s.fits(frame, output)) {
                    self.scaler = Some(Scaler::new(frame, output)?);
                }
                let scaler = self.scaler.as_mut().expect("the scaler was just made");
                scaler.scale(frame)?;
                Some(scaler.picture())
            }
            _ => None,
        };
        Ok(Frame::new(picture, converted))
    }

    fn decode_entry(&mut self, n: usize) -> Result<()> {
        let key_frame = self.track.key_frame_before(n);
        let is_behind = self.shown.is_some_and(|shown| n < shown) || key_frame < self.started_at;
        if is_behind || key_frame > self.next + 10 {
            self.start_at(key_frame)?;
        }
        // The decoder leaves a frame out if it depends on more than its key frame.
        let earliest = (0..2).fold(key_frame, |at, _| self.track.earlier_key_frame(at));
        while !self.reach(n)? && self.started_at > earliest {
            self.start_at(self.track.earlier_key_frame(self.started_at))?;
        }
        Ok(())
    }

    /// Decodes up to entry `n`. Returns whether there is a frame for it.
    fn reach(&mut self, n: usize) -> Result<bool> {
        while self.shown != Some(n) {
            if self.ahead_entry.is_none() {
                self.ahead_entry = self.decode_next()?;
            }
            match self.ahead_entry {
                Some(entry) if entry <= n => {
                    std::mem::swap(&mut self.decoded, &mut self.ahead);
                    self.shown = self.ahead_entry.take();
                }
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Goes on with the packet at a place in decoding order, or one before it.
    fn start_at(&mut self, mut position: usize) -> Result<()> {
        self.shown = None;
        self.ahead_entry = None;
        // Behind every frame, so the next one asked for starts here again if this fails.
        self.started_at = usize::MAX;
        for _ in 0..SEEKS_BEFORE_REOPENING {
            if let Some(found) = self.seek_to(position)?
                && found <= position
            {
                (self.next, self.started_at) = (found, position);
                return Ok(());
            }
            position = self.track.earlier_key_frame(position);
        }
        self.demuxer = open_demuxer(&self.source, self.stream)?;
        self.flush();
        (self.next, self.started_at) = (0, 0);
        Ok(())
    }

    /// Returns the place of the packet it arrived at, if that can be told.
    fn seek_to(&mut self, position: usize) -> Result<Option<usize>> {
        let entry = self.track.entries[self.track.entries[position].nth_decoded];
        for by_position in [self.seek_by_position, !self.seek_by_position] {
            let (to, flag) = if by_position {
                (entry.file_pos, ffi::AVSEEK_FLAG_BYTE)
            } else {
                (entry.original_pts, ffi::AVSEEK_FLAG_BACKWARD)
            };
            if by_position && to < 0 || !self.seek(to, flag) {
                continue;
            }
            for unknown in 0..UNKNOWN_PACKETS {
                if !self.read_packet()? {
                    break;
                }
                let Some(found) = self.place_of_packet() else {
                    continue;
                };
                self.seek_by_position = by_position;
                if unknown == 0 {
                    self.packet_waits = true;
                    return Ok(Some(found));
                }
                let Some(first) = found.checked_sub(unknown) else {
                    break;
                };
                return Ok(self.seek(to, flag).then_some(first));
            }
        }
        Ok(None)
    }

    fn seek(&mut self, to: i64, flag: u32) -> bool {
        self.flush();
        let (ctx, stream) = (self.demuxer.as_ptr(), self.stream as c_int);
        unsafe { ffi::av_seek_frame(ctx, stream, to, flag as c_int) >= 0 }
    }

    fn flush(&mut self) {
        unsafe { ffi::avcodec_flush_buffers(self.decoder.context_mut()) };
        self.packet_waits = false;
        self.seeks += 1;
    }

    fn place_of_packet(&self) -> Option<usize> {
        let packet = self.packet.as_ref();
        let time = if self.track.uses_dts {
            packet.dts
        } else {
            packet.pts
        };
        let key = self.packet.has_flag(ffi::AV_PKT_FLAG_KEY);
        let discarded = self.packet.has_flag(ffi::AV_PKT_FLAG_DISCARD);
        self.track.find_packet(packet.pos, time, key, discarded)
    }

    /// Returns false at the end of the file.
    fn read_packet(&mut self) -> Result<bool> {
        loop {
            self.packet.clear();
            if !self.demuxer.read(&mut self.packet)? {
                return Ok(false);
            }
            if self.packet.as_ref().stream_index as usize == self.stream {
                return Ok(true);
            }
        }
    }

    /// Decodes the next frame into `ahead` and returns its entry, or none at the end of the file.
    fn decode_next(&mut self) -> Result<Option<usize>> {
        loop {
            let ctx = self.decoder.context_mut();
            match unsafe { ffi::avcodec_receive_frame(ctx, self.ahead.as_mut()) } {
                0 => {
                    let place = self.ahead.as_ref().pts.wrapping_sub(self.seeks * PLACES);
                    let entry = usize::try_from(place)
                        .ok()
                        .and_then(|n| self.track.frame_of_packet(n));
                    // The second field of a frame can come out on its own.
                    if entry.is_some() && self.shown.is_none_or(|shown| entry > Some(shown)) {
                        return Ok(entry);
                    }
                    continue;
                }
                END_OF_FILE => return Ok(None),
                _ => {}
            }
            if !self.packet_waits && !self.read_packet()? {
                unsafe { ffi::avcodec_send_packet(self.decoder.context_mut(), std::ptr::null()) };
                continue;
            }
            self.packet_waits = false;
            self.follow_packet();
            self.packet.as_mut().pts = self.seeks * PLACES + self.next as i64;
            self.next += 1;
            // An empty packet would end the decoding.
            if self.packet.as_ref().size > 0 {
                let ctx = self.decoder.context_mut();
                unsafe { ffi::avcodec_send_packet(ctx, self.packet.as_ref()) };
            }
        }
    }

    /// A demuxer can split a damaged file into other packets after a seek.
    fn follow_packet(&mut self) {
        let e = &self.track.entries;
        let position = self.packet.as_ref().pos;
        let is_at = |n: usize| {
            e.get(n)
                .is_some_and(|d| e[d.nth_decoded].file_pos == position)
        };
        if position >= 0
            && !is_at(self.next)
            && let Some(n) = (self.next.saturating_sub(10)..self.next + 50).find(|&n| is_at(n))
        {
            self.next = n;
        }
    }

    fn read_properties(&mut self) -> Result<()> {
        let ctx = self.decoder.context();
        if ctx.width <= 0 || ctx.height <= 0 {
            return Err(Error::Unsupported("the video has no size".to_string()));
        }
        let stream = self.demuxer.stream(self.stream);

        let mut frame_rate = self.average_frame_rate();
        unsafe {
            ffi::av_reduce(
                &mut frame_rate.1,
                &mut frame_rate.0,
                frame_rate.1.into(),
                frame_rate.0.into(),
                c_int::MAX.into(),
            );
        }
        let frame_rate = common_frame_rate(frame_rate);

        let sar = Some(ctx.sample_aspect_ratio)
            .filter(|r| r.num > 0 && r.den > 0)
            .unwrap_or(stream.sample_aspect_ratio);
        let (rotation, flip) = orientation(self.demuxer.parameters(self.stream));
        self.properties = Properties {
            frame_count: self.track.shown.len(),
            frame_rate,
            sample_aspect_ratio: (sar.num, sar.den),
            rotation,
            flip,
        };
        Ok(())
    }

    fn average_frame_rate(&self) -> (c_int, c_int) {
        let unit = self.demuxer.stream(self.stream).time_base;
        let (mut num, mut den) = (unit.den, unit.num);
        if num <= 0 || den <= 0 {
            (num, den) = (30, 1);
        }
        let e = &self.track.entries;
        match self.track.shown.len() {
            0 => {}
            1 if self.track.last_duration > 0 => {
                den = den.saturating_mul(self.track.last_duration.try_into().unwrap_or(c_int::MAX));
            }
            1 => {}
            frames => {
                let span = e[e.len() - 1].pts.wrapping_sub(e[0].pts) as f64;
                let (ms_num, ms_den) = self.track.time_base;
                let span_ms = span * ms_num as f64 / ms_den as f64;
                (num, den) = (1_000_000, (span_ms * 1000.0 / (frames - 1) as f64) as c_int);
            }
        }
        (num, den)
    }
}

/// A frame the decoder leaves out is replaced by the one before it, or the first there is.
fn shown_picture<'a>(
    shown: Option<usize>,
    decoded: &'a Picture,
    ahead: &'a Picture,
) -> &'a Picture {
    if shown.is_some() { decoded } else { ahead }
}

fn open_demuxer(source: &Path, stream: usize) -> Result<Demuxer> {
    let mut demuxer = Demuxer::open(source)?;
    if stream >= demuxer.stream_count() {
        return Err(Error::IndexMismatch);
    }
    for other in (0..demuxer.stream_count()).filter(|&n| n != stream) {
        demuxer.discard(other);
    }
    Ok(demuxer)
}

fn open_decoder(
    demuxer: &Demuxer,
    stream: usize,
    track: &Track,
    options: Options,
) -> Result<Decoder> {
    let parameters = demuxer.parameters(stream);
    let codec = Decoder::find(parameters)
        .ok_or_else(|| Error::Unsupported("FFmpeg has no decoder for the video".to_string()))?;
    Decoder::open(codec, parameters, |ctx| {
        ctx.thread_count = options.threads.max(1).into();
        // Without it, FFmpeg keeps columns the stream crops on the left.
        ctx.flags |= ffi::AV_CODEC_FLAG_UNALIGNED as c_int;
        // The most H.264 allows: https://github.com/Nevcairiel/LAVFilters/issues/113
        ctx.has_b_frames = match track.reorder_depth {
            depth if depth > 0 && ctx.codec_id == ffi::AV_CODEC_ID_H264 => 15,
            depth => depth,
        };
        if ctx.codec_id == ffi::AV_CODEC_ID_AV1 && options.grain == GrainMode::Export {
            ctx.export_side_data |= ffi::AV_CODEC_EXPORT_DATA_FILM_GRAIN as c_int;
        }
    })
}

/// Timestamps are rounded, so the average of a constant rate is slightly off.
fn common_frame_rate((num, den): (c_int, c_int)) -> (c_int, c_int) {
    let fps = f64::from(num) / f64::from(den);
    for common in [24, 25, 30, 48, 50, 60, 100, 120] {
        let whole = f64::from(common);
        let ntsc = whole / 1.001;
        let tolerance = (whole - ntsc) / 2.0;
        if (fps - whole).abs() < tolerance {
            return (common, 1);
        }
        if common % 25 != 0 && (fps - ntsc).abs() < tolerance {
            return (common * 1000, 1001);
        }
    }
    (num, den)
}

fn orientation(parameters: &ffi::AVCodecParameters) -> (i32, Flip) {
    let matrix = unsafe {
        ffi::av_packet_side_data_get(
            parameters.coded_side_data,
            parameters.nb_coded_side_data,
            ffi::AV_PKT_DATA_DISPLAYMATRIX,
        )
        .as_ref()
    }
    .filter(|m| m.size >= size_of::<[i32; 9]>());
    let Some(matrix) = matrix else {
        return (0, Flip::None);
    };
    let mut m: [i32; 9] = unsafe { matrix.data.cast::<[i32; 9]>().read_unaligned() };
    let mirrored = i64::from(m[0]) * i64::from(m[4]) - i64::from(m[1]) * i64::from(m[3]) < 0;
    let angle = unsafe {
        if mirrored {
            ffi::av_display_matrix_flip(m.as_mut_ptr(), 1, 0);
        }
        ffi::av_display_rotation_get(m.as_ptr()).round() as i32
    };
    match (mirrored, angle) {
        (true, 180) => (0, Flip::Vertical),
        // The angle is for the frame as shown, and a mirrored one turns the other way.
        (true, _) => (angle.rem_euclid(360), Flip::Horizontal),
        (false, _) => ((-angle).rem_euclid(360), Flip::None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rounded_average_becomes_the_rate_it_stands_for() {
        assert_eq!(common_frame_rate((1_000_000, 41_708)), (24_000, 1001));
        assert_eq!(common_frame_rate((1_000_000, 41_666)), (24, 1));
        assert_eq!(common_frame_rate((1_000_000, 40_000)), (25, 1));
        assert_eq!(common_frame_rate((1_000_000, 16_683)), (60_000, 1001));
        assert_eq!(common_frame_rate((1_000_000, 31_227)), (1_000_000, 31_227));
    }
}
