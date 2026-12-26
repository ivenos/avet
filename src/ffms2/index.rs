use std::ffi::c_int;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::path::Path;

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

use super::av::{BitstreamFilter, Decoder, Demuxer, Packet, Parser};
use super::error::{Error, Result, io, out_of_memory};
use super::ffi;
use super::track::{Entry, Fields, PacketSize, Track, Traits};

const INDEX_ID: u32 = 0x5392_0873;
/// FFMS2 5.0, which reads the index files written here and writes the ones read here.
const FFMS2_VERSION: u32 = 5 << 24;
const INDEX_VERSION: u16 = 8;
const STOP_AT_ERRORS: u32 = 0;

#[derive(Debug, Clone)]
pub struct Index {
    pub tracks: Vec<Track>,
    error_handling: u32,
    signature: Signature,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Signature {
    size: i64,
    sha1: [u8; 20],
}

fn library_versions() -> [u32; 4] {
    unsafe {
        [
            ffi::avutil_version(),
            ffi::avformat_version(),
            ffi::avcodec_version(),
            ffi::swscale_version(),
        ]
    }
}

impl Index {
    /// `progress` gets the bytes read and the size of the file.
    pub fn build(
        source: &Path,
        mut progress: impl FnMut(u64, u64) -> ControlFlow<()>,
    ) -> Result<Self> {
        let mut demuxer = Demuxer::open(source)?;
        let signature = Signature::of(source)?;
        let uses_dts = demuxer.format_name().to_bytes() == b"nuv";
        let is_mpeg = demuxer.is_mpeg();

        let mut tracks = Vec::new();
        let mut parsing = Vec::new();
        for n in 0..demuxer.stream_count() {
            let stream = demuxer.stream(n);
            tracks.push(Track {
                kind: demuxer.parameters(n).codec_type as u8,
                time_base: (
                    i64::from(stream.time_base.num) * 1000,
                    i64::from(stream.time_base.den),
                ),
                uses_dts,
                has_timestamps: true,
                discontinuous: demuxer.has_discontinuous_timestamps(),
                ..Track::default()
            });
            let video = VideoParsing::new(&demuxer, n)?;
            if video.is_none() {
                demuxer.discard(n);
            }
            parsing.push(video);
        }

        let mut packet = Packet::new()?;
        loop {
            packet.clear();
            if !demuxer.read(&mut packet)? {
                break;
            }
            if let Some((done, size)) = demuxer.progress()
                && progress(done, size).is_break()
            {
                return Err(Error::Cancelled);
            }
            let n = packet.as_ref().stream_index as usize;
            // Some demuxers add streams while they read.
            if let Some(Some(video)) = parsing.get_mut(n) {
                video.add(&mut tracks[n], &packet, is_mpeg)?;
            }
        }

        let is_asf = demuxer.format_name().to_bytes() == b"asf";
        for (n, (track, video)) in tracks.iter_mut().zip(&parsing).enumerate() {
            let (codec, reorder_depth) = video.as_ref().map_or((ffi::AV_CODEC_ID_NONE, 0), |v| {
                let ctx = v.decoder.context();
                (ctx.codec_id, ctx.has_b_frames)
            });
            track.finish(Traits {
                is_mpeg,
                hides_fields: codec == ffi::AV_CODEC_ID_H264 && !is_asf,
                counts_pictures: counts_pictures(codec),
                resets_count: codec == ffi::AV_CODEC_ID_H264,
                orders_by_type: matches!(
                    codec,
                    ffi::AV_CODEC_ID_MPEG1VIDEO
                        | ffi::AV_CODEC_ID_MPEG2VIDEO
                        | ffi::AV_CODEC_ID_MPEG4
                ),
                wrap_bits: demuxer.stream(n).pts_wrap_bits,
                reorder_depth,
            })?;
            track.has_lone_fields =
                codec == ffi::AV_CODEC_ID_HEVC && track.entries.iter().any(|e| e.second_field);
        }
        Ok(Index {
            tracks,
            error_handling: STOP_AT_ERRORS,
            signature,
        })
    }

    /// Known only right after [`Index::build`].
    pub fn jumps_back(&self) -> bool {
        self.tracks
            .iter()
            .find(|t| t.is_video())
            .is_some_and(|t| t.jumps_back)
    }

    /// Known only right after [`Index::build`].
    pub fn has_lone_fields(&self) -> bool {
        self.first_video_track()
            .is_some_and(|n| self.tracks[n].has_lone_fields)
    }

    /// Known only right after [`Index::build`].
    pub fn packets(&self) -> &[PacketSize] {
        self.first_video_track()
            .map_or(&[], |n| &self.tracks[n].packets)
    }

    pub fn has_only_video(&self) -> bool {
        !self.tracks.iter().any(Track::goes_with_video)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(io(format!("open {}", path.display())))?;
        let mut input = BufReader::new(ZlibDecoder::new(file));
        let mut r = Fields(&mut input);

        let invalid = |what: &str| Err(Error::Index(format!("{} {what}", path.display())));
        if r.u32()? != INDEX_ID {
            return invalid("is not an index file");
        }
        if (r.u32()?, r.u16()?) != (FFMS2_VERSION, INDEX_VERSION) {
            return invalid("is from another FFMS2 version");
        }
        let track_count = r.u32()?;
        let error_handling = r.u32()?;
        if [r.u32()?, r.u32()?, r.u32()?, r.u32()?] != library_versions() {
            return invalid("is from another FFmpeg version");
        }
        let signature = Signature {
            size: r.i64()?,
            sha1: r.bytes()?,
        };
        if r.u32()? != 0 {
            return invalid("was made with demuxer options, which are not supported");
        }
        let mut tracks = (0..track_count)
            .map(|_| Track::read(&mut input))
            .collect::<Result<Vec<_>>>()?;
        let mut added = Fields(&mut input);
        for track in &mut tracks {
            track.misread_by_ffms2 = added.bool()?;
        }
        Ok(Index {
            tracks,
            error_handling,
            signature,
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let failed = || io(format!("write {}", path.display()));
        let file = File::create(path).map_err(failed())?;
        let mut out = BufWriter::new(ZlibEncoder::new(file, Compression::new(5)));
        self.write(&mut out).map_err(failed())?;
        let encoder = out.into_inner().map_err(|e| failed()(e.into_error()))?;
        encoder.finish().map_err(failed())?;
        Ok(())
    }

    fn write(&self, out: &mut impl Write) -> std::io::Result<()> {
        out.write_all(&INDEX_ID.to_le_bytes())?;
        out.write_all(&FFMS2_VERSION.to_le_bytes())?;
        out.write_all(&INDEX_VERSION.to_le_bytes())?;
        out.write_all(&(self.tracks.len() as u32).to_le_bytes())?;
        out.write_all(&self.error_handling.to_le_bytes())?;
        for version in library_versions() {
            out.write_all(&version.to_le_bytes())?;
        }
        out.write_all(&self.signature.size.to_le_bytes())?;
        out.write_all(&self.signature.sha1)?;
        out.write_all(&0u32.to_le_bytes())?;
        self.tracks.iter().try_for_each(|t| t.write(out))?;
        // FFMS2 stops reading after the last track.
        self.tracks
            .iter()
            .try_for_each(|t| out.write_all(&[t.misread_by_ffms2.into()]))
    }

    /// FFMS2 returns other frames than [`VideoSource`](super::VideoSource) with this index.
    pub fn is_misread_by_ffms2(&self) -> bool {
        self.first_video_track()
            .is_some_and(|n| self.tracks[n].misread_by_ffms2)
    }

    pub fn first_video_track(&self) -> Option<usize> {
        self.tracks
            .iter()
            .position(|t| t.is_video() && !t.shown.is_empty())
    }

    /// Whether the index was made from this file as it is now, by its size, start and end.
    pub fn belongs_to(&self, source: &Path) -> Result<bool> {
        Ok(Signature::of(source)? == self.signature)
    }
}

impl Signature {
    fn of(source: &Path) -> Result<Self> {
        const PART: u64 = 1024 * 1024;
        let failed = || io(format!("read {}", source.display()));

        let mut file = File::open(source).map_err(failed())?;
        let size = file.metadata().map_err(failed())?.len();
        let mut parts = Vec::new();
        (&file)
            .take(PART)
            .read_to_end(&mut parts)
            .map_err(failed())?;
        if size > PART {
            file.seek(SeekFrom::Start(size - PART)).map_err(failed())?;
            file.take(PART).read_to_end(&mut parts).map_err(failed())?;
        }

        let mut sha1 = [0; 20];
        unsafe {
            let mut sha = ffi::av_sha_alloc();
            if sha.is_null() {
                return Err(out_of_memory("allocate a checksum"));
            }
            ffi::av_sha_init(sha, 160);
            ffi::av_sha_update(sha, parts.as_ptr(), parts.len() as _);
            ffi::av_sha_final(sha, sha1.as_mut_ptr());
            ffi::av_freep((&raw mut sha).cast());
        }
        Ok(Signature {
            size: size as i64,
            sha1,
        })
    }
}

/// As in FFmpeg's mpeg4_unpack_bframes, in bytes.
const LARGEST_PLACEHOLDER: c_int = 19;

struct VideoParsing {
    decoder: Decoder,
    parser: Option<Parser>,
    /// Gives each frame a packet of its own if two are packed into one.
    unpacker: Option<BitstreamFilter>,
    field: ffi::AVPictureStructure,
}

impl VideoParsing {
    fn new(demuxer: &Demuxer, n: usize) -> Result<Option<Self>> {
        let parameters = demuxer.parameters(n);
        let is_cover = demuxer.stream(n).disposition & ffi::AV_DISPOSITION_ATTACHED_PIC as c_int;
        if parameters.codec_type != ffi::AVMEDIA_TYPE_VIDEO || is_cover != 0 {
            return Ok(None);
        }
        let Some(codec) = Decoder::find(parameters) else {
            return Ok(None);
        };
        Ok(Some(VideoParsing {
            decoder: Decoder::open(codec, parameters, |_| {})?,
            parser: Parser::new(parameters.codec_id),
            unpacker: match parameters.codec_id {
                ffi::AV_CODEC_ID_MPEG4 => {
                    BitstreamFilter::open(c"mpeg4_unpack_bframes", parameters)?
                }
                _ => None,
            },
            field: ffi::AV_PICTURE_STRUCTURE_UNKNOWN,
        }))
    }

    fn add(&mut self, track: &mut Track, packet: &Packet, is_mpeg: bool) -> Result<()> {
        let p = packet.as_ref();
        let codec = self.decoder.context().codec_id;
        let is_mpeg4 = codec == ffi::AV_CODEC_ID_MPEG4;
        // Without a first timestamp there is none to count on, and decode times have to do.
        if track.entries.is_empty() && p.pts == ffi::AV_NOPTS_VALUE {
            track.uses_dts = true;
        }
        let mut pts = if track.uses_dts { p.dts } else { p.pts };
        if pts == ffi::AV_NOPTS_VALUE && !is_mpeg {
            // The alternate reference frames of VP8 and VP9 have neither timestamp nor duration.
            let alt_ref = matches!(codec, ffi::AV_CODEC_ID_VP8 | ffi::AV_CODEC_ID_VP9);
            if p.duration == 0 && !alt_ref {
                return Err(Error::Unsupported(
                    "a video packet has no timestamp and no duration".to_string(),
                ));
            }
            pts = track
                .entries
                .last()
                .map_or(0, |e| e.pts.wrapping_add(track.last_duration));
            track.has_timestamps = false;
        }

        let discarded = packet.has_flag(ffi::AV_PKT_FLAG_DISCARD);
        track.packets.push(PacketSize {
            pts: (p.pts != ffi::AV_NOPTS_VALUE).then_some(p.pts),
            size: p.size as u64,
            discarded,
        });
        let mut entry = Entry {
            pts,
            dts: p.dts,
            file_pos: p.pos,
            key: packet.has_flag(ffi::AV_PKT_FLAG_KEY),
            hidden: discarded,
            discarded,
            repeat_pict: -1,
            picture_type: ffi::AV_PICTURE_TYPE_NONE,
            ..Entry::default()
        };
        if let Some(parser) = &mut self.parser {
            let unpacked = match &mut self.unpacker {
                Some(unpacker) => unpacker.filter(packet)?,
                None => None,
            };
            let whole = unpacked.unwrap_or(packet);
            entry.placeholder = is_mpeg4 && whole.as_ref().size <= LARGEST_PLACEHOLDER;
            let parsed = parser.parse(&mut self.decoder, whole);
            entry.repeat_pict = parsed.repeat_pict;
            entry.picture_type = parsed.pict_type as ffi::AVPictureType;
            entry.hidden |= parsed.repeat_pict < 0;
            entry.picture_order = parsed.output_picture_number;
            entry.whole_frame = parsed.picture_structure == ffi::AV_PICTURE_STRUCTURE_FRAME;
            // An MP4 without a table of key frames counts every packet as one.
            entry.key &= match codec {
                ffi::AV_CODEC_ID_HEVC => parsed.key_frame == 1,
                ffi::AV_CODEC_ID_MPEG1VIDEO
                | ffi::AV_CODEC_ID_MPEG2VIDEO
                | ffi::AV_CODEC_ID_MPEG4 => entry.picture_type == ffi::AV_PICTURE_TYPE_I,
                _ => true,
            };
            if counts_pictures(codec) {
                let field = parsed.picture_structure;
                entry.second_field = completes_frame(&mut self.field, field);
            }
        }
        if p.size > 0 {
            let first = unsafe { *p.data };
            match codec {
                ffi::AV_CODEC_ID_VP8 => {
                    entry.picture_type = picture_type(first & 0x01 == 0);
                    entry.hidden |= first & 0x10 == 0;
                }
                ffi::AV_CODEC_ID_VP9 => entry.picture_type = picture_type(vp9_is_key(first)),
                // FFmpeg marks every frame as a key frame where the AVI has lost its index.
                ffi::AV_CODEC_ID_MSMPEG4V2 | ffi::AV_CODEC_ID_MSMPEG4V3 | ffi::AV_CODEC_ID_WMV1 => {
                    entry.key &= first >> 6 == 0
                }
                ffi::AV_CODEC_ID_WMV2 => entry.key &= first >> 7 == 0,
                _ => {}
            }
        }
        track.entries.push(entry);
        if !discarded {
            track.last_duration = p.duration;
        }
        Ok(())
    }
}

/// H.264 and HEVC can have one field per packet, and two of them make one frame.
fn completes_frame(open: &mut ffi::AVPictureStructure, field: ffi::AVPictureStructure) -> bool {
    let pair = matches!(
        (*open, field),
        (
            ffi::AV_PICTURE_STRUCTURE_BOTTOM_FIELD,
            ffi::AV_PICTURE_STRUCTURE_TOP_FIELD
        ) | (
            ffi::AV_PICTURE_STRUCTURE_TOP_FIELD,
            ffi::AV_PICTURE_STRUCTURE_BOTTOM_FIELD
        )
    );
    *open = if pair {
        ffi::AV_PICTURE_STRUCTURE_UNKNOWN
    } else {
        field
    };
    pair
}

fn counts_pictures(codec: ffi::AVCodecID) -> bool {
    matches!(codec, ffi::AV_CODEC_ID_H264 | ffi::AV_CODEC_ID_HEVC)
}

fn picture_type(key: bool) -> ffi::AVPictureType {
    if key {
        ffi::AV_PICTURE_TYPE_I
    } else {
        ffi::AV_PICTURE_TYPE_P
    }
}

/// The first byte of a VP9 frame: marker, profile, show_existing_frame, then frame_type.
fn vp9_is_key(first: u8) -> bool {
    let shift = u8::from(first & 0x30 == 0x30);
    let shows_existing = first & (0x08 >> shift) != 0;
    let inter = first & (0x04 >> shift) != 0;
    !shows_existing && !inter
}

/// Seconds of every packet of the first video track, and whether it holds a key frame.
pub fn video_times(source: &Path) -> Result<Vec<(f64, bool)>> {
    let mut demuxer = Demuxer::open(source)?;
    let streams = 0..demuxer.stream_count();
    let is_video = |&n: &usize| demuxer.parameters(n).codec_type == ffi::AVMEDIA_TYPE_VIDEO;
    let Some(video) = streams.clone().find(is_video) else {
        return Ok(Vec::new());
    };
    for n in streams.filter(|&n| n != video) {
        demuxer.discard(n);
    }
    let base = demuxer.stream(video).time_base;
    let mut packet = Packet::new()?;
    let mut times = Vec::new();
    loop {
        packet.clear();
        if !demuxer.read(&mut packet)? {
            return Ok(times);
        }
        let read = packet.as_ref();
        let time = [read.pts, read.dts]
            .into_iter()
            .find(|&t| t != ffi::AV_NOPTS_VALUE);
        if let Some(time) = time.filter(|_| read.stream_index as usize == video) {
            let seconds = time as f64 * f64::from(base.num) / f64::from(base.den);
            times.push((seconds, packet.has_flag(ffi::AV_PKT_FLAG_KEY)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_second_of_two_opposite_fields_completes_a_frame() {
        const TOP: ffi::AVPictureStructure = ffi::AV_PICTURE_STRUCTURE_TOP_FIELD;
        const BOTTOM: ffi::AVPictureStructure = ffi::AV_PICTURE_STRUCTURE_BOTTOM_FIELD;
        const FRAME: ffi::AVPictureStructure = ffi::AV_PICTURE_STRUCTURE_FRAME;

        let second = |fields: &[ffi::AVPictureStructure]| {
            let mut open = ffi::AV_PICTURE_STRUCTURE_UNKNOWN;
            fields
                .iter()
                .map(|&f| completes_frame(&mut open, f))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            second(&[TOP, BOTTOM, TOP, BOTTOM]),
            [false, true, false, true]
        );
        assert_eq!(
            second(&[BOTTOM, TOP, TOP, BOTTOM]),
            [false, true, false, true]
        );
        assert_eq!(second(&[TOP, TOP, BOTTOM]), [false, false, true]);
        assert_eq!(
            second(&[TOP, FRAME, BOTTOM, TOP]),
            [false, false, false, true]
        );
    }

    #[test]
    fn the_size_of_every_packet_is_noted() {
        let ivf = include_bytes!("../grain/tests/resized.ivf");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resized.ivf");
        std::fs::write(&path, ivf).unwrap();
        let mut sizes = Vec::new();
        let mut at = 32;
        while at < ivf.len() {
            let size = u32::from_le_bytes(ivf[at..at + 4].try_into().unwrap());
            sizes.push(u64::from(size));
            at += 12 + size as usize;
        }
        let index = Index::build(&path, |_, _| ControlFlow::Continue(())).unwrap();
        let noted: Vec<u64> = index.packets().iter().map(|p| p.size).collect();
        assert_eq!(noted, sizes);
        assert_eq!(sizes.len(), 6);
    }
}
