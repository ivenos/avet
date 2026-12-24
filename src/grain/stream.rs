use super::fit::FrameGrain;
use anyhow::{Context, Result, bail};
use rabbit_av1::bits::{BitWriter, write_leb128};
use rabbit_av1::frame::NUM_REF_FRAMES;
use rabbit_av1::ivf::{IvfReader, IvfWriter};
use rabbit_av1::obu::OBU_FRAME;
use rabbit_av1::{ChromaFormat, CodedFrame, GrainParams, ObuKind, StreamParser};
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;

pub struct Layout {
    pub width: usize,
    pub height: usize,
    pub depth: u8,
    /// For every coded frame the place where it is shown first.
    shown: Vec<Option<usize>>,
    pub frames: usize,
    pub size_changes: bool,
}

fn open(path: &Path) -> Result<IvfReader<BufReader<File>>> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    IvfReader::new(BufReader::new(file)).with_context(|| format!("read {}", path.display()))
}

impl Layout {
    pub fn read(path: &Path) -> Result<Layout> {
        let mut reader = open(path)?;
        let mut parser = StreamParser::new();
        let mut out = Layout {
            width: 0,
            height: 0,
            depth: 8,
            shown: Vec::new(),
            frames: 0,
            size_changes: false,
        };
        let mut slots: [Option<usize>; NUM_REF_FRAMES] = [None; NUM_REF_FRAMES];
        while let Some(packet) = reader.next_packet()? {
            for obu in parser.parse_packet(&packet.data)? {
                if let ObuKind::Sequence(sequence) = &obu.kind {
                    out.depth = sequence.bit_depth;
                }
                let ObuKind::Frame(frame) = obu.kind else {
                    continue;
                };
                let header = &frame.header;
                if header.show_existing_frame {
                    let coded = slots[header.frame_to_show];
                    if let Some(coded) = coded {
                        out.shown[coded].get_or_insert(out.frames);
                    }
                    out.frames += 1;
                    if header.is_key() {
                        slots = [coded; NUM_REF_FRAMES];
                    }
                    continue;
                }
                let (width, height) =
                    (header.upscaled_width as usize, header.frame_height as usize);
                if out.shown.is_empty() {
                    (out.width, out.height) = (width, height);
                } else if (out.width, out.height) != (width, height) {
                    out.size_changes = true;
                }
                for (i, slot) in slots.iter_mut().enumerate() {
                    if header.refresh_frame_flags >> i & 1 == 1 {
                        *slot = Some(out.shown.len());
                    }
                }
                out.shown.push(header.show_frame.then_some(out.frames));
                out.frames += usize::from(header.show_frame);
            }
        }
        if out.frames == 0 {
            bail!("no AV1 frames in {}", path.display());
        }
        Ok(out)
    }
}

/// Copies the stream with new film grain. The sequence header announces film grain even when no
/// frame has any: Matroska wants one sequence header for the whole track.
pub fn write(input: &Path, output: &Path, layout: &Layout, grain: &[FrameGrain]) -> Result<()> {
    let mut reader = open(input)?;
    let file = File::create(output).with_context(|| format!("create {}", output.display()))?;
    let mut writer = IvfWriter::new(BufWriter::new(file), &reader.header)?;
    let mut parser = StreamParser::new();
    let mut coded = 0;
    let mut header_copy: Option<Vec<u8>> = None;
    while let Some(packet) = reader.next_packet()? {
        let obus = parser.parse_packet(&packet.data)?;
        let mut out = Vec::with_capacity(packet.data.len() + 256);
        for obu in &obus {
            let payload = &packet.data[obu.payload.clone()];
            let changed = match &obu.kind {
                ObuKind::Sequence(sequence) => {
                    let mut bytes = payload.to_vec();
                    bytes[sequence.film_grain_bit >> 3] |= 0x80 >> (sequence.film_grain_bit & 7);
                    Some(bytes)
                }
                ObuKind::Frame(frame) if !frame.header.show_existing_frame => {
                    let format = parser
                        .format()
                        .context("a frame comes before the sequence header")?;
                    let whole = obu.obu_type == OBU_FRAME;
                    let own = layout
                        .shown
                        .get(coded)
                        .copied()
                        .flatten()
                        .and_then(|i| grain.get(i));
                    coded += 1;
                    let bytes = frame_payload(payload, frame, format, whole, own);
                    header_copy = (!whole).then(|| bytes.clone());
                    Some(bytes)
                }
                ObuKind::FrameCopy => header_copy.clone(),
                _ => None,
            };
            let bytes = changed.as_deref().unwrap_or(payload);
            out.extend_from_slice(&packet.data[obu.prefix.clone()]);
            if obu.has_size {
                write_leb128(&mut out, bytes.len() as u64);
            }
            out.extend_from_slice(bytes);
        }
        writer.write_packet(packet.pts, &out)?;
    }
    writer.finish()?.flush()?;
    Ok(())
}

fn frame_payload(
    payload: &[u8],
    frame: &CodedFrame,
    format: ChromaFormat,
    whole: bool,
    grain: Option<&FrameGrain>,
) -> Vec<u8> {
    let header = &frame.header;
    let mut w = BitWriter::new();
    w.copy_bits(payload, 0, header.grain_bit);
    if header.grain_allowed() {
        let params = grain
            .map(|g| (g.seed, params(g).normalized(format)))
            .filter(|(_, p)| !p.is_empty());
        w.bit(params.is_some());
        if let Some((seed, params)) = params {
            w.bits(u32::from(seed), 16);
            if header.is_inter() {
                w.bit(true);
            }
            params.write(&mut w, format);
        }
    }
    if whole {
        w.align();
        w.extend(&payload[frame.header_end_bit.div_ceil(8)..]);
    } else {
        w.trailing_bits();
    }
    w.finish()
}

fn params(grain: &FrameGrain) -> GrainParams {
    let [luma, cb, cr] = &grain.planes;
    let chroma = !cb.points.is_empty() || !cr.points.is_empty();
    let mut points = luma.points.clone();
    if points.is_empty() && chroma {
        points.push([128, 0]);
    }
    let coefficients = |plane: &super::fit::PlaneGrain| {
        let mut taps = plane.filter.taps.to_vec();
        taps.push(plane.filter.luma);
        taps
    };
    let shaped = grain
        .planes
        .iter()
        .find(|p| !p.points.is_empty())
        .map(|p| &p.filter);
    GrainParams {
        ar_coeff_lag: 3,
        ar_coeff_shift: shaped.map_or(7, |f| f.shift),
        grain_scale_shift: shaped.map_or(0, |f| f.scale),
        scaling_shift: grain.scaling_shift,
        overlap_flag: true,
        cb_mult: 128,
        cb_luma_mult: 192,
        cb_offset: 256,
        cr_mult: 128,
        cr_luma_mult: 192,
        cr_offset: 256,
        scaling_points_y: points,
        scaling_points_cb: cb.points.clone(),
        scaling_points_cr: cr.points.clone(),
        ar_coeffs_y: luma.filter.taps.to_vec(),
        ar_coeffs_cb: coefficients(cb),
        ar_coeffs_cr: coefficients(cr),
        ..GrainParams::default()
    }
}
