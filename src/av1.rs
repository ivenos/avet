use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_FRAME_HEADER: u8 = 3;
const OBU_METADATA: u8 = 5;
const OBU_FRAME: u8 = 6;
const METADATA_TYPE_HDR_CLL: u8 = 1;
const METADATA_TYPE_HDR_MDCV: u8 = 2;
const METADATA_TYPE_ITUT_T35: u8 = 4;

struct Obu<'a> {
    kind: u8,
    payload: &'a [u8],
    raw: &'a [u8],
}

fn read_leb128(buf: &[u8], mut pos: usize) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for i in 0..8 {
        let byte = *buf.get(pos)?;
        pos += 1;
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, pos));
        }
    }
    None
}

fn write_leb128(mut value: usize, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// OBUs of one temporal unit; every OBU has to carry its size, as in IVF and Matroska.
fn parse_obus(tu: &[u8]) -> Result<Vec<Obu<'_>>> {
    let mut obus = Vec::new();
    let mut pos = 0;
    while pos < tu.len() {
        let header = tu[pos];
        ensure!(header & 0x02 != 0, "OBU without a size field");
        let extension = usize::from(header & 0x04 != 0);
        let (size, start) = read_leb128(tu, pos + 1 + extension).context("truncated OBU header")?;
        let end = usize::try_from(size)
            .ok()
            .and_then(|s| start.checked_add(s))
            .filter(|&e| e <= tu.len())
            .context("OBU runs past the end of its temporal unit")?;
        obus.push(Obu {
            kind: (header >> 3) & 0x0f,
            payload: &tu[start..end],
            raw: &tu[pos..end],
        });
        pos = end;
    }
    Ok(obus)
}

/// First bits of the uncompressed header: show_existing_frame, frame_type (2), show_frame.
fn is_shown_frame(obu: &Obu, reduced_still_picture_header: bool) -> bool {
    if !matches!(obu.kind, OBU_FRAME | OBU_FRAME_HEADER) {
        return false;
    }
    reduced_still_picture_header || obu.payload.first().is_some_and(|b| b & 0x90 != 0)
}

fn write_t35_metadata_obu(message: &[u8], out: &mut Vec<u8>) {
    let payload_len = 1 + message.len() + 1;
    out.push((OBU_METADATA << 3) | 0x02);
    write_leb128(payload_len, out);
    out.push(METADATA_TYPE_ITUT_T35);
    out.extend_from_slice(message);
    out.push(0x80);
}

fn read_ivf_header(r: &mut impl Read, path: &Path) -> Result<Vec<u8>> {
    let mut header = vec![0u8; 32];
    r.read_exact(&mut header)
        .with_context(|| format!("read IVF header of {}", path.display()))?;
    ensure!(
        &header[..4] == b"DKIF",
        "{} is not an IVF file",
        path.display()
    );
    let len = usize::from(u16::from_le_bytes([header[6], header[7]]));
    ensure!(
        len >= 32,
        "{} has an IVF header of {len} bytes",
        path.display()
    );
    header.resize(len, 0);
    r.read_exact(&mut header[32..])
        .with_context(|| format!("read IVF header of {}", path.display()))?;
    Ok(header)
}

/// `(pts, temporal unit)`, or None at the end of the file.
fn read_ivf_frame(r: &mut impl Read) -> Result<Option<(u64, Vec<u8>)>> {
    let mut head = [0u8; 12];
    if r.read(&mut head[..1]).context("read IVF frame header")? == 0 {
        return Ok(None);
    }
    r.read_exact(&mut head[1..])
        .context("truncated IVF frame header")?;
    let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let pts = u64::from_le_bytes([
        head[4], head[5], head[6], head[7], head[8], head[9], head[10], head[11],
    ]);
    // Growing into the read: a corrupt size field would otherwise allocate 4 GiB up front.
    let mut data = Vec::new();
    r.by_ref()
        .take(size as u64)
        .read_to_end(&mut data)
        .context("read IVF frame")?;
    ensure!(
        data.len() == size,
        "truncated IVF frame: {} of {size} bytes",
        data.len()
    );
    Ok(Some((pts, data)))
}

fn write_ivf_frame(w: &mut impl Write, pts: u64, data: &[u8]) -> Result<()> {
    let size = u32::try_from(data.len()).context("IVF frame larger than 4 GiB")?;
    w.write_all(&size.to_le_bytes())?;
    w.write_all(&pts.to_le_bytes())?;
    w.write_all(data)?;
    Ok(())
}

/// Puts `messages[n]`, ITU-T T.35 payloads from the country code on, in front of the
/// n-th shown frame. Hidden frames get none, as SVT-AV1 does with its own metadata.
pub fn insert_t35_metadata(path: &Path, messages: &[Vec<Vec<u8>>]) -> Result<()> {
    let tmp = path.with_extension("ivf.part");
    let mut r =
        BufReader::new(File::open(path).with_context(|| format!("open {}", path.display()))?);
    let mut w =
        BufWriter::new(File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?);

    let header = read_ivf_header(&mut r, path)?;
    w.write_all(&header)?;

    let mut reduced_still_picture_header = false;
    let mut shown = 0usize;
    let mut out = Vec::new();
    while let Some((pts, tu)) = read_ivf_frame(&mut r)? {
        out.clear();
        for obu in parse_obus(&tu)? {
            if obu.kind == OBU_SEQUENCE_HEADER {
                reduced_still_picture_header = obu.payload.first().is_some_and(|b| b & 0x08 != 0);
            }
            if is_shown_frame(&obu, reduced_still_picture_header) {
                let Some(frame) = messages.get(shown) else {
                    bail!(
                        "{} shows more frames than the {} decoded for it",
                        path.display(),
                        messages.len()
                    );
                };
                for message in frame {
                    write_t35_metadata_obu(message, &mut out);
                }
                shown += 1;
            }
            out.extend_from_slice(obu.raw);
        }
        write_ivf_frame(&mut w, pts, &out)?;
    }
    ensure!(
        shown == messages.len(),
        "{} shows {shown} frames, but {} were decoded for it",
        path.display(),
        messages.len()
    );

    let file = w.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()
        .with_context(|| format!("flush {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("rename {} to {}", tmp.display(), path.display()))
}

#[derive(Debug, PartialEq)]
pub struct SequenceHeader {
    pub film_grain: bool,
    pub full_range: bool,
}

/// The first sequence header of an IVF file.
pub fn sequence_header(path: &Path) -> Result<SequenceHeader> {
    let mut r =
        BufReader::new(File::open(path).with_context(|| format!("open {}", path.display()))?);
    read_ivf_header(&mut r, path)?;
    while let Some((_, tu)) =
        read_ivf_frame(&mut r).with_context(|| format!("read {}", path.display()))?
    {
        if let Some(obu) = parse_obus(&tu)?
            .into_iter()
            .find(|o| o.kind == OBU_SEQUENCE_HEADER)
        {
            return parse_sequence_header(obu.payload)
                .with_context(|| format!("{} has a truncated sequence header", path.display()));
        }
    }
    bail!("{} has no sequence header", path.display())
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn f(&mut self, n: u32) -> Option<u64> {
        let mut value = 0;
        for _ in 0..n {
            let byte = self.data.get(self.pos / 8)?;
            value = (value << 1) | u64::from((byte >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        Some(value)
    }

    fn flag(&mut self) -> Option<bool> {
        self.f(1).map(|b| b == 1)
    }

    fn uvlc(&mut self) -> Option<()> {
        let mut leading_zeros = 0;
        while !self.flag()? {
            leading_zeros += 1;
        }
        if leading_zeros < 32 {
            self.f(leading_zeros)?;
        }
        Some(())
    }
}

/// sequence_header_obu() of the AV1 specification, 5.5, read up to its last field.
fn parse_sequence_header(payload: &[u8]) -> Option<SequenceHeader> {
    let mut b = Bits {
        data: payload,
        pos: 0,
    };
    let profile = b.f(3)?;
    b.f(1)?;
    let reduced_still_picture_header = b.flag()?;
    if reduced_still_picture_header {
        b.f(5)?;
    } else {
        let mut buffer_delay_length = None;
        if b.flag()? {
            b.f(64)?;
            if b.flag()? {
                b.uvlc()?;
            }
            if b.flag()? {
                buffer_delay_length = Some(b.f(5)? as u32 + 1);
                b.f(42)?;
            }
        }
        let initial_display_delay_present = b.flag()?;
        for _ in 0..=b.f(5)? {
            b.f(12)?;
            if b.f(5)? > 7 {
                b.f(1)?;
            }
            if let Some(n) = buffer_delay_length
                && b.flag()?
            {
                b.f(2 * n + 1)?;
            }
            if initial_display_delay_present && b.flag()? {
                b.f(4)?;
            }
        }
    }
    let width_bits = b.f(4)? as u32 + 1;
    let height_bits = b.f(4)? as u32 + 1;
    b.f(width_bits + height_bits)?;
    if !reduced_still_picture_header && b.flag()? {
        b.f(7)?;
    }
    b.f(3)?;
    if !reduced_still_picture_header {
        b.f(4)?;
        let order_hint = b.flag()?;
        if order_hint {
            b.f(2)?;
        }
        let screen_content_tools = b.flag()? || b.flag()?;
        if screen_content_tools && !b.flag()? {
            b.f(1)?;
        }
        if order_hint {
            b.f(3)?;
        }
    }
    b.f(3)?;

    let high_bitdepth = b.flag()?;
    let twelve_bit = profile == 2 && high_bitdepth && b.flag()?;
    let mono_chrome = profile != 1 && b.flag()?;
    let (primaries, transfer, matrix) = if b.flag()? {
        (b.f(8)?, b.f(8)?, b.f(8)?)
    } else {
        (2, 2, 2)
    };
    let full_range = if mono_chrome {
        b.flag()?
    } else {
        let srgb = (primaries, transfer, matrix) == (1, 13, 0);
        let full_range = srgb || b.flag()?;
        let subsampled_420 = !srgb
            && match profile {
                0 => true,
                1 => false,
                _ => twelve_bit && b.flag()? && b.flag()?,
            };
        if subsampled_420 {
            b.f(2)?;
        }
        let _separate_uv_delta_q = b.f(1)?;
        full_range
    };
    Some(SequenceHeader {
        film_grain: b.flag()?,
        full_range,
    })
}

/// Complete frames in an IVF file, read from the frame headers alone.
pub fn ivf_frame_count(path: &Path) -> Result<u64> {
    IvfFrames::default().read(path)
}

#[derive(Default)]
pub struct IvfFrames {
    pos: u64,
    frames: u64,
}

impl IvfFrames {
    pub fn read(&mut self, path: &Path) -> Result<u64> {
        let mut r =
            BufReader::new(File::open(path).with_context(|| format!("open {}", path.display()))?);
        let len = r
            .get_ref()
            .metadata()
            .with_context(|| format!("stat {}", path.display()))?
            .len();
        if self.pos == 0 {
            read_ivf_header(&mut r, path)?;
            self.pos = r.stream_position()?;
        } else {
            r.seek(SeekFrom::Start(self.pos))?;
        }
        let mut head = [0u8; 12];
        while self.pos + 12 <= len {
            r.read_exact(&mut head)
                .with_context(|| format!("read {}", path.display()))?;
            let size = u64::from(u32::from_le_bytes([head[0], head[1], head[2], head[3]]));
            if self.pos + 12 + size > len {
                break;
            }
            r.seek_relative(size as i64)?;
            self.pos += 12 + size;
            self.frames += 1;
        }
        Ok(self.frames)
    }
}

/// Joins IVF files into one with continuous timestamps; returns the frame count.
pub fn concat_ivf(inputs: &[PathBuf], output: &Path) -> Result<u64> {
    ensure!(!inputs.is_empty(), "no chunks to join");
    let mut w = BufWriter::new(
        File::create(output).with_context(|| format!("create {}", output.display()))?,
    );
    let mut frames = 0u64;
    let mut first: Option<Vec<u8>> = None;
    for input in inputs {
        let mut r =
            BufReader::new(File::open(input).with_context(|| format!("open {}", input.display()))?);
        let header = read_ivf_header(&mut r, input)?;
        // Codec, frame size and time base; a mismatch would play back at the wrong rate.
        match &first {
            None => {
                w.write_all(&header)?;
                first = Some(header);
            }
            Some(f) => ensure!(
                f[8..24] == header[8..24],
                "{} was encoded with other stream parameters than {}",
                input.display(),
                inputs[0].display()
            ),
        }
        while let Some((_, frame)) =
            read_ivf_frame(&mut r).with_context(|| format!("read {}", input.display()))?
        {
            write_ivf_frame(&mut w, frames, &frame)?;
            frames += 1;
        }
    }

    let mut file = w.into_inner().map_err(|e| e.into_error())?;
    file.seek(SeekFrom::Start(24))?;
    file.write_all(&u32::try_from(frames).unwrap_or(u32::MAX).to_le_bytes())?;
    file.sync_all()
        .with_context(|| format!("flush {}", output.display()))?;
    Ok(frames)
}

/// av1C with only the sequence header and HDR static metadata left, or None when it has
/// nothing else. Per-frame metadata does not belong there, HDR10+ forbids it outright.
pub fn av1c_without_frame_metadata(av1c: &[u8]) -> Option<Vec<u8>> {
    let obus = parse_obus(av1c.get(4..)?).ok()?;
    let keep = |obu: &Obu| {
        obu.kind == OBU_SEQUENCE_HEADER
            || (obu.kind == OBU_METADATA
                && matches!(
                    obu.payload.first(),
                    Some(&(METADATA_TYPE_HDR_CLL | METADATA_TYPE_HDR_MDCV))
                ))
    };
    if obus.iter().all(keep) {
        return None;
    }
    let mut out = av1c[..4].to_vec();
    for obu in obus.iter().filter(|o| keep(o)) {
        out.extend_from_slice(obu.raw);
    }
    Some(out)
}

#[cfg(test)]
mod tests;
