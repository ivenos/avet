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
}

/// The first sequence header of a source's video, from its codec configuration or its first packet.
pub fn source_sequence_header(path: &Path) -> Result<Option<SequenceHeader>> {
    let mut cmd = std::process::Command::new(crate::ext::external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-c", "copy", "-frames:v", "1"])
        .args(["-bsf:v", "dump_extra=freq=all", "-f", "data", "pipe:1"]);
    let out = crate::ext::output_with_timeout(&mut cmd, 300, "ffmpeg reading the first packet")?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg reading the first packet",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    Ok(first_sequence_header(&out.stdout))
}

#[derive(serde::Deserialize)]
struct GrainProbe {
    #[serde(default)]
    frames: Vec<GrainFrame>,
}

#[derive(serde::Deserialize)]
struct GrainFrame {
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

#[derive(serde::Deserialize)]
struct SideData {
    #[serde(default)]
    side_data_type: String,
}

impl GrainProbe {
    fn applies_film_grain(&self) -> bool {
        self.frames.iter().any(|f| {
            f.side_data_list
                .iter()
                .any(|d| d.side_data_type == "Film grain parameters")
        })
    }
}

/// Whether a frame applies film grain, in 5 seconds from each of ten points spread over the frames.
pub fn frames_apply_film_grain(path: &Path, timestamps_ms: &[f64]) -> Result<bool> {
    for secs in grain_sample_secs(timestamps_ms) {
        let interval = format!("{secs:.3}{}", crate::interlace::SAMPLE_WINDOW);
        let probe = crate::ext::ffprobe_json::<GrainProbe>(
            &[
                "-v",
                "error",
                "-export_side_data",
                "film_grain",
                "-select_streams",
                "v:0",
                "-read_intervals",
                &interval,
                "-show_entries",
                "frame_side_data=side_data_type",
                "-of",
                "json",
            ],
            path,
        );
        match probe {
            Ok(p) if p.applies_film_grain() => return Ok(true),
            Ok(_) => {}
            Err(e) if crate::job::is_transient(&e) => {
                return Err(e).context("read the film grain of the source");
            }
            // ffprobe ends with an error on a demuxer that cannot seek.
            Err(_) => {}
        }
    }
    Ok(false)
}

fn grain_sample_secs(timestamps_ms: &[f64]) -> Vec<f64> {
    const POINTS: usize = 10;
    let mut secs: Vec<f64> = (0..POINTS)
        .filter_map(|k| timestamps_ms.get(k * timestamps_ms.len() / POINTS))
        .map(|ms| ms / 1000.0)
        .collect();
    secs.dedup();
    secs
}

/// Up to the first sequence header only: a packet's last OBU may leave out its size.
fn first_sequence_header(data: &[u8]) -> Option<SequenceHeader> {
    // av1C sets the bit an OBU header leaves clear, and has four bytes before its OBUs (AV1-ISOBMFF 2.3).
    let mut pos = if data.first()? & 0x80 != 0 { 4 } else { 0 };
    while pos < data.len() {
        let header = data[pos];
        if header & 0x02 == 0 {
            return None;
        }
        let extension = usize::from(header & 0x04 != 0);
        let (size, start) = read_leb128(data, pos + 1 + extension)?;
        let end = start
            .checked_add(usize::try_from(size).ok()?)
            .filter(|&e| e <= data.len())?;
        if (header >> 3) & 0x0f == OBU_SEQUENCE_HEADER {
            return parse_sequence_header(&data[start..end]);
        }
        pos = end;
    }
    None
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
    if mono_chrome {
        b.f(1)?;
    } else {
        let srgb = (primaries, transfer, matrix) == (1, 13, 0);
        if !srgb {
            b.f(1)?;
        }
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
    }
    Some(SequenceHeader {
        film_grain: b.flag()?,
    })
}

/// The film grain of one frame: AV1's film_grain_params() with every value loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilmGrain {
    pub seed: u16,
    pub model: GrainModel,
}

/// Field for field as in libaom's grain table, the format of SVT-AV1's `--fgs-table`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrainModel {
    pub ar_coeff_lag: u8,
    pub ar_coeff_shift: u8,
    pub grain_scale_shift: u8,
    pub scaling_shift: u8,
    pub chroma_scaling_from_luma: bool,
    pub overlap: bool,
    pub cb_mult: u8,
    pub cb_luma_mult: u8,
    pub cb_offset: u16,
    pub cr_mult: u8,
    pub cr_luma_mult: u8,
    pub cr_offset: u16,
    pub y_points: Vec<[u8; 2]>,
    pub cb_points: Vec<[u8; 2]>,
    pub cr_points: Vec<[u8; 2]>,
    pub ar_coeffs_y: Vec<i8>,
    pub ar_coeffs_cb: Vec<i8>,
    pub ar_coeffs_cr: Vec<i8>,
}

// SVT-AV1 seeds each later frame of a table entry with the seed before it plus 3381, skipping 0.
fn next_seed(seed: u16) -> u16 {
    match seed.wrapping_add(3381) {
        0 => 7391,
        next => next,
    }
}

/// Where frame `n` of an encoder run starts in an `--fgs-table`.
fn table_time(n: u64, fps_num: u32, fps_den: u32) -> u64 {
    if n == 0 {
        return 0;
    }
    // SVT-AV1 looks frame n up at n * 10^7 * fps_den / fps_num; half a frame earlier takes its rounding.
    let time = u128::from(2 * n - 1) * 10_000_000 * u128::from(fps_den) / (2 * u128::from(fps_num));
    u64::try_from(time).unwrap_or(u64::MAX)
}

/// An SVT-AV1 `--fgs-table` that gives frame n of the encoder run `frames[n]`, or no grain.
pub fn grain_table(frames: &[Option<FilmGrain>], fps_num: u32, fps_den: u32) -> String {
    let mut table = String::from("filmgrn1\n");
    let time = |n: usize| table_time(n as u64, fps_num, fps_den);
    let mut written: Option<&GrainModel> = None;
    let mut n = 0;
    while n < frames.len() {
        let Some(first) = &frames[n] else {
            n += 1;
            continue;
        };
        let mut end = n + 1;
        let mut seed = first.seed;
        while let Some(Some(next)) = frames.get(end) {
            if next.model != first.model || next.seed != next_seed(seed) {
                break;
            }
            seed = next.seed;
            end += 1;
        }
        let update = written != Some(&first.model);
        table += &format!(
            "E {} {} 1 {} {}\n",
            time(n),
            time(end),
            first.seed,
            u8::from(update)
        );
        if update {
            write_grain_model(&mut table, &first.model);
            written = Some(&first.model);
        }
        n = end;
    }
    if written.is_none() {
        table += &format!("E 0 {} 0 0 0\n", time(frames.len().max(1)));
    }
    table
}

fn write_grain_model(table: &mut String, m: &GrainModel) {
    let points = |points: &[[u8; 2]]| {
        points
            .iter()
            .fold(points.len().to_string(), |line, [x, y]| {
                format!("{line} {x} {y}")
            })
    };
    let coeffs = |coeffs: &[i8]| coeffs.iter().map(|c| format!(" {c}")).collect::<String>();
    *table += &format!(
        "\tp {} {} {} {} {} {} {} {} {} {} {} {}\n",
        m.ar_coeff_lag,
        m.ar_coeff_shift,
        m.grain_scale_shift,
        m.scaling_shift,
        u8::from(m.chroma_scaling_from_luma),
        u8::from(m.overlap),
        m.cb_mult,
        m.cb_luma_mult,
        m.cb_offset,
        m.cr_mult,
        m.cr_luma_mult,
        m.cr_offset,
    );
    *table += &format!(
        "\tsY {}\n\tsCb {}\n\tsCr {}\n",
        points(&m.y_points),
        points(&m.cb_points),
        points(&m.cr_points)
    );
    *table += &format!(
        "\tcY{}\n\tcCb{}\n\tcCr{}\n",
        coeffs(&m.ar_coeffs_y),
        coeffs(&m.ar_coeffs_cb),
        coeffs(&m.ar_coeffs_cr)
    );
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
mod tests {
    use super::*;

    fn obu(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![(kind << 3) | 0x02];
        write_leb128(payload.len(), &mut out);
        out.extend_from_slice(payload);
        out
    }

    fn ivf(tus: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"DKIF".to_vec();
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(b"AV01");
        out.extend_from_slice(&[0x80, 0x07, 0x38, 0x04]);
        out.extend_from_slice(&24u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&(tus.len() as u32).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        for (pts, tu) in tus.iter().enumerate() {
            write_ivf_frame(&mut out, pts as u64, tu).unwrap();
        }
        out
    }

    fn frames(data: &[u8]) -> Vec<Vec<u8>> {
        let mut r = std::io::Cursor::new(data);
        read_ivf_header(&mut r, Path::new("t.ivf")).unwrap();
        std::iter::from_fn(|| read_ivf_frame(&mut r).unwrap().map(|(_, tu)| tu)).collect()
    }

    fn kinds(tu: &[u8]) -> Vec<u8> {
        parse_obus(tu).unwrap().iter().map(|o| o.kind).collect()
    }

    const TD: u8 = 2;

    #[test]
    fn a_frame_size_past_the_end_of_the_file_is_an_error_not_an_allocation() {
        let mut data = ivf(&[]);
        data.extend_from_slice(&u32::MAX.to_le_bytes());
        data.extend_from_slice(&0u64.to_le_bytes());
        data.extend_from_slice(b"four");

        let mut r = std::io::Cursor::new(data);
        read_ivf_header(&mut r, Path::new("t.ivf")).unwrap();
        assert!(read_ivf_frame(&mut r).is_err());
    }

    #[test]
    fn a_frame_cut_off_by_a_full_disk_is_not_counted() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("00001.ivf");
        let tu = [obu(TD, &[]), obu(OBU_FRAME, &[0x10, 0xAA, 0xBB])].concat();
        let data = ivf(&[tu.clone(), tu.clone()]);

        std::fs::write(&path, &data).unwrap();
        assert_eq!(ivf_frame_count(&path).unwrap(), 2);
        for cut in [1, tu.len() + 6] {
            std::fs::write(&path, &data[..data.len() - cut]).unwrap();
            assert_eq!(ivf_frame_count(&path).unwrap(), 1, "cut {cut} bytes");
        }
    }

    #[test]
    fn a_file_still_being_written_is_counted_on_from_the_last_whole_frame() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("00001.ivf");
        let tu = [obu(TD, &[]), obu(OBU_FRAME, &[0x10, 0xAA, 0xBB])].concat();
        let data = ivf(&[tu.clone(), tu.clone(), tu.clone()]);
        let frame = 12 + tu.len();
        let mut counter = IvfFrames::default();

        assert!(counter.read(&path).is_err(), "not created yet");
        for (written, frames) in [
            (32, 0),
            (32 + 5, 0),
            (32 + frame - 1, 0),
            (32 + frame, 1),
            (32 + frame + 12, 1),
            (32 + 2 * frame, 2),
            (32 + 3 * frame - 1, 2),
        ] {
            std::fs::write(&path, &data[..written]).unwrap();
            assert_eq!(counter.read(&path).unwrap(), frames, "{written} bytes");
            assert_eq!(
                counter.read(&path).unwrap(),
                frames,
                "{written} bytes again"
            );
        }

        let mut grown = data.clone();
        grown[32..32 + 2 * frame].fill(0xFF);
        std::fs::write(&path, &grown).unwrap();
        assert_eq!(
            counter.read(&path).unwrap(),
            3,
            "read on, not from the start"
        );
        assert_eq!(ivf_frame_count(&path).unwrap(), 0);

        let mut early = IvfFrames::default();
        std::fs::write(&path, &data[..20]).unwrap();
        assert!(early.read(&path).is_err(), "half a file header");
        std::fs::write(&path, &data).unwrap();
        assert_eq!(early.read(&path).unwrap(), 3);
    }

    #[test]
    fn leb128_round_trips_multi_byte_sizes() {
        for value in [0usize, 127, 128, 300, 1 << 20] {
            let mut buf = Vec::new();
            write_leb128(value, &mut buf);
            assert_eq!(read_leb128(&buf, 0), Some((value as u64, buf.len())));
        }
    }

    #[test]
    fn metadata_lands_before_each_shown_frame_and_never_on_a_hidden_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("00001.ivf");
        // Key frame; hidden ARF plus shown frame; show_existing_frame of the ARF.
        let tus = [
            [
                obu(TD, &[]),
                obu(OBU_SEQUENCE_HEADER, &[0x00, 0x00]),
                obu(OBU_FRAME, &[0x10, 0xAA]),
            ]
            .concat(),
            [
                obu(TD, &[]),
                obu(OBU_FRAME, &[0x20, 0xBB]),
                obu(OBU_FRAME, &[0x30, 0xCC]),
            ]
            .concat(),
            [obu(TD, &[]), obu(OBU_FRAME_HEADER, &[0x80])].concat(),
        ];
        std::fs::write(&path, ivf(&tus)).unwrap();

        let big = vec![0xB5; 200];
        let messages = vec![
            vec![vec![0xB5, 1]],
            vec![big.clone(), vec![0xB5, 2]],
            vec![vec![0xB5, 3]],
        ];
        insert_t35_metadata(&path, &messages).unwrap();

        let out = frames(&std::fs::read(&path).unwrap());
        assert_eq!(
            kinds(&out[0]),
            [TD, OBU_SEQUENCE_HEADER, OBU_METADATA, OBU_FRAME]
        );
        assert_eq!(
            kinds(&out[1]),
            [TD, OBU_FRAME, OBU_METADATA, OBU_METADATA, OBU_FRAME]
        );
        assert_eq!(kinds(&out[2]), [TD, OBU_METADATA, OBU_FRAME_HEADER]);

        let second = parse_obus(&out[1]).unwrap();
        assert_eq!(second[1].payload, [0x20, 0xBB]);
        let mut expected = vec![METADATA_TYPE_ITUT_T35];
        expected.extend_from_slice(&big);
        expected.push(0x80);
        assert_eq!(second[2].payload, expected);
        assert!(!dir.path().join("00001.ivf.part").exists());
    }

    #[test]
    fn extension_headers_and_still_pictures_are_read_right() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("00001.ivf");
        let with_extension = [vec![(OBU_FRAME << 3) | 0x06, 0x08, 0x02], vec![0x10, 0xAA]].concat();
        // reduced_still_picture_header: no show bits, every frame is shown.
        let tus = [
            [
                obu(OBU_SEQUENCE_HEADER, &[0x08]),
                obu(OBU_FRAME, &[0x00, 0xBB]),
            ]
            .concat(),
            with_extension.clone(),
        ];
        std::fs::write(&path, ivf(&tus)).unwrap();

        insert_t35_metadata(&path, &[vec![vec![0xB5, 1]], vec![vec![0xB5, 2]]]).unwrap();

        let out = frames(&std::fs::read(&path).unwrap());
        assert_eq!(
            kinds(&out[0]),
            [OBU_SEQUENCE_HEADER, OBU_METADATA, OBU_FRAME]
        );
        assert_eq!(kinds(&out[1]), [OBU_METADATA, OBU_FRAME]);
        assert!(out[1].ends_with(&with_extension));
    }

    #[test]
    fn a_frame_count_that_does_not_match_the_decode_is_an_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("00001.ivf");
        let tu = [obu(TD, &[]), obu(OBU_FRAME, &[0x10])].concat();
        std::fs::write(&path, ivf(&[tu.clone(), tu])).unwrap();

        assert!(insert_t35_metadata(&path, &[vec![]]).is_err());
        assert!(insert_t35_metadata(&path, &[vec![], vec![], vec![]]).is_err());
    }

    #[test]
    fn joined_chunks_count_on_across_the_seam() {
        let dir = tempfile::TempDir::new().unwrap();
        let tu = |b: u8| [obu(TD, &[]), obu(OBU_FRAME, &[0x10, b])].concat();
        let a = dir.path().join("a.ivf");
        let b = dir.path().join("b.ivf");
        std::fs::write(&a, ivf(&[tu(1), tu(2)])).unwrap();
        std::fs::write(&b, ivf(&[tu(3)])).unwrap();

        let out = dir.path().join("video.ivf");
        assert_eq!(concat_ivf(&[a, b], &out).unwrap(), 3);

        let data = std::fs::read(&out).unwrap();
        assert_eq!(u32::from_le_bytes(data[24..28].try_into().unwrap()), 3);
        let pts: Vec<u64> = (0..3)
            .scan(32usize, |pos, _| {
                let size = u32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap()) as usize;
                let pts = u64::from_le_bytes(data[*pos + 4..*pos + 12].try_into().unwrap());
                *pos += 12 + size;
                Some(pts)
            })
            .collect();
        assert_eq!(pts, [0, 1, 2]);
        assert_eq!(frames(&data), [tu(1), tu(2), tu(3)]);

        assert_eq!(ivf_frame_count(&dir.path().join("a.ivf")).unwrap(), 2);
        assert_eq!(ivf_frame_count(&out).unwrap(), 3);

        let mut other_rate = ivf(&[tu(4)]);
        other_rate[16..20].copy_from_slice(&30u32.to_le_bytes());
        let c = dir.path().join("c.ivf");
        std::fs::write(&c, other_rate).unwrap();
        assert!(concat_ivf(&[dir.path().join("a.ivf"), c], &out).is_err());
    }

    use proptest::prelude::*;

    #[derive(Debug, Clone)]
    enum Picture {
        Hidden(Vec<u8>),
        Shown(Vec<u8>),
        ShowExisting(Vec<u8>),
    }

    fn picture() -> impl Strategy<Value = Picture> {
        let body = prop::collection::vec(any::<u8>(), 0..40);
        prop_oneof![
            (any::<u8>(), body.clone())
                .prop_map(|(b, rest)| Picture::Hidden([vec![b & 0x6F], rest].concat())),
            (any::<u8>(), body.clone())
                .prop_map(|(b, rest)| Picture::Shown([vec![(b & 0x7F) | 0x10], rest].concat())),
            (any::<u8>(), body)
                .prop_map(|(b, rest)| Picture::ShowExisting([vec![b | 0x80], rest].concat())),
        ]
    }

    /// Temporal units of hidden frames followed by one shown frame, with padding around.
    fn temporal_units() -> impl Strategy<Value = Vec<Vec<u8>>> {
        let tu = (
            prop::collection::vec(picture(), 0..4),
            picture(),
            any::<bool>(),
            prop::collection::vec(any::<u8>(), 0..300),
        )
            .prop_map(|(mut hidden, shown, pad, padding)| {
                hidden.retain(|p| matches!(p, Picture::Hidden(_)));
                let shown = match shown {
                    Picture::Hidden(b) => Picture::Shown([vec![0x10], b].concat()),
                    p => p,
                };
                let mut out = obu(TD, &[]);
                for p in hidden.iter().chain(std::iter::once(&shown)) {
                    out.extend(match p {
                        Picture::Hidden(b) | Picture::Shown(b) => obu(OBU_FRAME, b),
                        Picture::ShowExisting(b) => obu(OBU_FRAME_HEADER, b),
                    });
                }
                if pad {
                    out.extend(obu(15, &padding));
                }
                out
            });
        prop::collection::vec(tu, 1..12).prop_map(|mut tus| {
            tus[0] = [obu(OBU_SEQUENCE_HEADER, &[0x00, 0x00]), tus[0].clone()].concat();
            tus
        })
    }

    fn metadata_changes_nothing_else(
        tus: &[Vec<u8>],
        messages: &[Vec<Vec<u8>>],
    ) -> Result<(), TestCaseError> {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("c.ivf");
        std::fs::write(&path, ivf(tus)).unwrap();

        insert_t35_metadata(&path, messages).unwrap();
        let out = frames(&std::fs::read(&path).unwrap());
        prop_assert_eq!(out.len(), tus.len());

        for ((got, original), wanted) in out.iter().zip(tus).zip(messages) {
            let obus = parse_obus(got).unwrap();
            let stripped: Vec<u8> = obus
                .iter()
                .filter(|o| o.kind != OBU_METADATA)
                .flat_map(|o| o.raw.to_vec())
                .collect();
            prop_assert_eq!(&stripped, original);

            let shown = obus.iter().position(|o| is_shown_frame(o, false)).unwrap();
            let before: Vec<&[u8]> = obus[..shown]
                .iter()
                .rev()
                .take_while(|o| o.kind == OBU_METADATA)
                .map(|o| o.payload)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            prop_assert_eq!(before.len(), wanted.len());
            for (payload, message) in before.iter().zip(wanted) {
                let expected = [&[METADATA_TYPE_ITUT_T35][..], message, &[0x80]].concat();
                prop_assert_eq!(*payload, expected.as_slice());
            }
            prop_assert_eq!(
                obus.iter().filter(|o| o.kind == OBU_METADATA).count(),
                wanted.len()
            );
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn inserting_metadata_changes_nothing_but_the_metadata(
            tus in temporal_units(),
            seed in prop::collection::vec(prop::collection::vec(prop::collection::vec(any::<u8>(), 1..200), 0..3), 12),
        ) {
            metadata_changes_nothing_else(&tus, &seed[..tus.len()])?;
        }

        #[test]
        fn joining_keeps_every_frame_in_order(sizes in prop::collection::vec(1usize..20, 1..8)) {
            let dir = tempfile::TempDir::new().unwrap();
            let mut inputs = Vec::new();
            let mut expected = Vec::new();
            for (c, n) in sizes.iter().enumerate() {
                let tus: Vec<Vec<u8>> = (0..*n).map(|i| [obu(TD, &[]), obu(OBU_FRAME, &[0x10, c as u8, i as u8])].concat()).collect();
                let path = dir.path().join(format!("{c}.ivf"));
                std::fs::write(&path, ivf(&tus)).unwrap();
                expected.extend(tus);
                inputs.push(path);
            }
            let out = dir.path().join("video.ivf");
            prop_assert_eq!(concat_ivf(&inputs, &out).unwrap(), expected.len() as u64);
            let data = std::fs::read(&out).unwrap();
            prop_assert_eq!(frames(&data), expected);
        }

        #[test]
        fn leb128_round_trips(value in 0usize..(1 << 56)) {
            let mut buf = Vec::new();
            write_leb128(value, &mut buf);
            prop_assert_eq!(read_leb128(&buf, 0), Some((value as u64, buf.len())));
        }
    }

    #[test]
    fn a_frame_shown_again_counts_as_shown() {
        let tu = [
            obu(OBU_SEQUENCE_HEADER, &[0x00, 0x00]),
            obu(TD, &[]),
            obu(OBU_FRAME_HEADER, &[0x80]),
        ]
        .concat();
        metadata_changes_nothing_else(&[tu], &[vec![]]).unwrap();
    }

    #[test]
    fn av1c_keeps_the_sequence_header_and_static_hdr_only() {
        let seq = obu(OBU_SEQUENCE_HEADER, &[0x00, 0x00, 0x00]);
        let mdcv = obu(OBU_METADATA, &[METADATA_TYPE_HDR_MDCV, 1, 2, 0x80]);
        let t35 = obu(
            OBU_METADATA,
            &[METADATA_TYPE_ITUT_T35, 0xB5, 0x00, 0x3C, 0x80],
        );
        let av1c = [vec![0x81, 0x05, 0x4c, 0x00], seq.clone(), mdcv.clone(), t35].concat();

        let trimmed = av1c_without_frame_metadata(&av1c).unwrap();
        assert_eq!(trimmed, [vec![0x81, 0x05, 0x4c, 0x00], seq, mdcv].concat());
        assert_eq!(av1c_without_frame_metadata(&trimmed), None);
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    // Sequence headers from SVT-AV1, SVT-AV1-Essential, SVT-AV1-HDR and aomenc, with the
    // film_grain_params_present that ffmpeg's trace_headers reads in them.
    const SEQUENCE_HEADERS: &[(&str, &str, bool)] = &[
        ("svt-av1", "020000051daff5895f2808", false),
        ("svt-av1 --film-grain 20", "020000051daff5895f2818", true),
        ("essential --film-grain -1", "020000051daff5895f2818", true),
        ("hdr --noise 50", "020000051daff5895f2838", true),
        ("hdr with PQ tags", "020000051daff5895f2a12201228", false),
        ("aomenc", "00000002afff9b5f3008", false),
        ("aomenc --denoise-noise-level", "00000002afff9b5f3018", true),
        ("aomenc monochrome", "00000002afff9b5f3440", false),
        ("aomenc monochrome grain", "00000002afff9b5f34c0", true),
        ("aomenc 12-bit", "40000002afff9b5f3c61", false),
        ("aomenc 12-bit grain", "40000002afff9b5f3c63", true),
        ("aomenc 4:2:2", "40000002afff9b5f3830", true),
        ("aomenc 4:4:4", "20000002afff9b5f30c0", true),
        ("aomenc sRGB", "20000002afff9b5f3404340180", true),
        (
            "aomenc timing info",
            "040000000400000063400000baafff9b5f3018",
            true,
        ),
        (
            "aomenc decoder model",
            "040000000400000061780000000a530000035f915f90baafff9b5f3018",
            true,
        ),
        ("aomenc frame ids", "00000002affff036be6030", true),
        ("aomenc level 4.0 with tier", "0000006157ffcdaf980c", true),
        ("aomenc still picture", "18157ffdb018", true),
    ];

    #[test]
    fn film_grain_is_read_from_every_kind_of_sequence_header() {
        for &(made_by, hex, film_grain) in SEQUENCE_HEADERS {
            assert_eq!(
                parse_sequence_header(&unhex(hex)),
                Some(SequenceHeader { film_grain }),
                "{made_by}"
            );
        }
    }

    #[test]
    fn a_sequence_header_cut_short_reads_as_none() {
        for &(made_by, hex, ..) in SEQUENCE_HEADERS {
            let header = unhex(hex);
            let last_field_byte = header.len() - 2;
            assert_eq!(
                parse_sequence_header(&header[..last_field_byte]),
                None,
                "{made_by}"
            );
        }
    }

    #[test]
    fn the_sequence_header_is_found_in_a_first_packet_with_or_without_its_av1c() {
        let grain = unhex("020000051daff5895f2818");
        let plain = unhex("020000051daff5895f2808");
        let unsized_frame = [OBU_FRAME << 3, 0x10, 0xAA];
        let packet = [
            obu(TD, &[]),
            obu(OBU_SEQUENCE_HEADER, &grain),
            unsized_frame.to_vec(),
        ]
        .concat();
        assert_eq!(
            first_sequence_header(&packet),
            Some(SequenceHeader { film_grain: true })
        );

        let av1c = [
            vec![0x81, 0x08, 0x0c, 0x00],
            obu(OBU_SEQUENCE_HEADER, &plain),
        ]
        .concat();
        assert_eq!(
            first_sequence_header(&[av1c, packet].concat()),
            Some(SequenceHeader { film_grain: false })
        );

        assert_eq!(
            first_sequence_header(&[obu(TD, &[]), obu(OBU_FRAME, &[0x10])].concat()),
            None
        );
        assert_eq!(first_sequence_header(&[]), None);
    }

    #[test]
    fn the_grain_check_reads_from_ten_frames_spread_over_the_video_and_each_point_once() {
        let at_24_fps: Vec<f64> = (0..240).map(|n| f64::from(n) * 1000.0 / 24.0).collect();
        assert_eq!(
            grain_sample_secs(&at_24_fps),
            [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]
        );
        assert_eq!(grain_sample_secs(&[40.0, 80.0, 120.0]), [0.04, 0.08, 0.12]);
        assert!(grain_sample_secs(&[]).is_empty());
    }

    #[test]
    fn only_film_grain_side_data_counts_as_grain() {
        let probe = |json: &str| {
            serde_json::from_str::<GrainProbe>(json)
                .unwrap()
                .applies_film_grain()
        };
        assert!(probe(
            r#"{"frames": [{}, {"side_data_list": [{"side_data_type": "Film grain parameters", "components": [{}, {}, {}]}]}]}"#
        ));
        assert!(!probe(
            r#"{"frames": [{}, {"side_data_list": [{"side_data_type": "Mastering display metadata"}]}]}"#
        ));
        assert!(!probe(r#"{"frames": [{}, {}]}"#));
        assert!(!probe("{}"));
    }

    fn model(lag: u8, y_scaling: u8) -> GrainModel {
        let n = 2 * usize::from(lag) * (usize::from(lag) + 1);
        GrainModel {
            ar_coeff_lag: lag,
            ar_coeff_shift: 7,
            grain_scale_shift: 0,
            scaling_shift: 11,
            chroma_scaling_from_luma: false,
            overlap: true,
            cb_mult: 128,
            cb_luma_mult: 192,
            cb_offset: 256,
            cr_mult: 120,
            cr_luma_mult: 200,
            cr_offset: 300,
            y_points: vec![[0, y_scaling], [255, y_scaling]],
            cb_points: vec![[0, 20], [128, 30]],
            cr_points: vec![[64, 40]],
            ar_coeffs_y: (0..n).map(|i| i as i8 - 2).collect(),
            ar_coeffs_cb: (0..=n).map(|i| -(i as i8)).collect(),
            ar_coeffs_cr: vec![5; n + 1],
        }
    }

    fn run(model: &GrainModel, seed: u16, frames: usize) -> Vec<Option<FilmGrain>> {
        std::iter::successors(Some(seed), |&s| Some(next_seed(s)))
            .take(frames)
            .map(|seed| {
                Some(FilmGrain {
                    seed,
                    model: model.clone(),
                })
            })
            .collect()
    }

    fn entries(table: &str) -> Vec<&str> {
        table.lines().filter(|l| l.starts_with("E ")).collect()
    }

    #[test]
    fn grain_table_writes_the_model_in_libaom_order() {
        let table = grain_table(&run(&model(1, 50), 1000, 1), 25, 1);
        assert_eq!(
            table,
            "filmgrn1\n\
         E 0 200000 1 1000 1\n\
         \tp 1 7 0 11 0 1 128 192 256 120 200 300\n\
         \tsY 2 0 50 255 50\n\
         \tsCb 2 0 20 128 30\n\
         \tsCr 1 64 40\n\
         \tcY -2 -1 0 1\n\
         \tcCb 0 -1 -2 -3 -4\n\
         \tcCr 5 5 5 5 5\n"
        );
    }

    #[test]
    fn frames_whose_seeds_svt_av1_would_count_up_to_share_one_entry() {
        let table = grain_table(&run(&model(0, 50), 65000, 5), 25, 1);
        assert_eq!(entries(&table), ["E 0 1800000 1 65000 1"]);
    }

    #[test]
    fn next_seed_skips_zero_like_svt_av1() {
        assert_eq!(next_seed(1000), 4381);
        assert_eq!(next_seed(65000), 2845);
        assert_eq!(next_seed(u16::MAX - 3380), 7391);
    }

    #[test]
    fn a_seed_out_of_step_starts_an_entry_that_reuses_the_model() {
        let mut frames = run(&model(0, 50), 1000, 2);
        frames.extend(run(&model(0, 50), 9, 2));
        frames.extend(run(&model(0, 70), 9, 1));
        let table = grain_table(&frames, 25, 1);
        assert_eq!(
            entries(&table),
            [
                "E 0 600000 1 1000 1",
                "E 600000 1400000 1 9 0",
                "E 1400000 1800000 1 9 1"
            ]
        );
        assert_eq!(table.matches("\tp ").count(), 2);
    }

    #[test]
    fn frames_without_grain_fall_between_the_entries() {
        let mut frames = run(&model(0, 50), 1000, 1);
        frames.push(None);
        frames.extend(run(&model(0, 50), next_seed(next_seed(1000)), 1));
        let table = grain_table(&frames, 25, 1);
        assert_eq!(
            entries(&table),
            ["E 0 200000 1 1000 1", "E 600000 1000000 1 7762 0"]
        );
    }

    #[test]
    fn a_chunk_without_grain_gets_one_entry_that_applies_none() {
        assert_eq!(
            grain_table(&[None, None], 24000, 1001),
            "filmgrn1\nE 0 625625 0 0 0\n"
        );
    }

    #[test]
    fn every_frame_falls_inside_its_own_entry_at_the_time_svt_av1_looks_it_up() {
        for (num, den) in [
            (24000, 1001),
            (25, 1),
            (30000, 1001),
            (60, 1),
            (1000000, 31227),
        ] {
            for n in 0..100_000u64 {
                // app_film_grain.c computes this in long double; an exact fraction stands in for it.
                let looked_up = (
                    u128::from(n) * 10_000_000 * u128::from(den),
                    u128::from(num),
                );
                let at_least = |t: u64| u128::from(t) * looked_up.1 <= looked_up.0;
                assert!(at_least(table_time(n, num, den)), "{num}/{den} frame {n}");
                assert!(
                    !at_least(table_time(n + 1, num, den)),
                    "{num}/{den} frame {n}"
                );
            }
        }
    }
}
