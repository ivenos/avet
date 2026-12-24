use anyhow::{Context, Result, ensure};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const EBML_HEADER: u64 = 0x1A45_DFA3;
const SEGMENT: u64 = 0x1853_8067;
const TRACKS: u64 = 0x1654_AE6B;
const CLUSTER: u64 = 0x1F43_B675;
const TRACK_ENTRY: u64 = 0xAE;
const TRACK_NUMBER: u64 = 0xD7;
const CODEC_ID: u64 = 0x86;
const CODEC_PRIVATE: u64 = 0x63A2;
const SIMPLE_BLOCK: u64 = 0xA3;
const BLOCK_GROUP: u64 = 0xA0;
const BLOCK: u64 = 0xA1;
const VOID: u8 = 0xEC;

/// An element within a buffer; `size` is None for the unknown-size marker.
struct Element {
    id: u64,
    start: usize,
    data: usize,
    size: Option<u64>,
}

fn vint_len(first: u8) -> Option<usize> {
    (first != 0).then(|| first.leading_zeros() as usize + 1)
}

fn read_element(buf: &[u8], start: usize) -> Option<Element> {
    let id_len = vint_len(*buf.get(start)?)?;
    let id = buf
        .get(start..start + id_len)?
        .iter()
        .fold(0u64, |v, &b| v << 8 | u64::from(b));
    let size_pos = start + id_len;
    let size_len = vint_len(*buf.get(size_pos)?)?;
    let bytes = buf.get(size_pos..size_pos + size_len)?;
    let mask = if size_len == 8 { 0 } else { 0xFFu8 >> size_len };
    let value = bytes[1..]
        .iter()
        .fold(u64::from(bytes[0] & mask), |v, &b| v << 8 | u64::from(b));
    let unknown = value == (1u64 << (7 * size_len)) - 1;
    Some(Element {
        id,
        start,
        data: size_pos + size_len,
        size: (!unknown).then_some(value),
    })
}

fn children(buf: &[u8]) -> Vec<Element> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(el) = read_element(buf, pos) {
        let Some(end) = el
            .size
            .and_then(|s| el.data.checked_add(usize::try_from(s).ok()?))
        else {
            break;
        };
        if end > buf.len() {
            break;
        }
        pos = end;
        out.push(el);
    }
    out
}

fn write_vint(value: u64, len: usize, out: &mut Vec<u8>) {
    let marked = value | 1u64 << (7 * len);
    out.extend_from_slice(&marked.to_be_bytes()[8 - len..]);
}

/// The element rewritten to hold `data`, padded with a Void to its old length, so no
/// offset after it moves. None when the Void does not fit.
fn shrink_element(old: &[u8], el: &Element, data: &[u8]) -> Option<Vec<u8>> {
    let size_len = el.data - el.start - vint_len(old[el.start])?;
    let mut out = old[el.start..el.data - size_len].to_vec();
    write_vint(data.len() as u64, size_len, &mut out);
    out.extend_from_slice(data);

    let end = el.data + usize::try_from(el.size?).ok()?;
    let void_total = (end - el.start).checked_sub(out.len())?;
    let void_size_len = (1..=8)
        .find(|&n| void_total > n && ((void_total - 1 - n) as u64) < (1u64 << (7 * n)) - 1)?;
    out.push(VOID);
    write_vint(
        (void_total - 1 - void_size_len) as u64,
        void_size_len,
        &mut out,
    );
    out.resize(end - el.start, 0);
    Some(out)
}

/// Drops per-frame metadata OBUs from every AV1 track's av1C in `tracks`, in place.
fn trim_tracks(tracks: &mut [u8]) -> bool {
    let mut changed = false;
    for entry in children(tracks) {
        let Some(len) = entry.size.and_then(|s| usize::try_from(s).ok()) else {
            continue;
        };
        if entry.id != TRACK_ENTRY {
            continue;
        }
        let body = &tracks[entry.data..entry.data + len];
        let fields = children(body);
        let is_av1 = fields.iter().any(|f| {
            f.id == CODEC_ID
                && f.size
                    .is_some_and(|s| body.get(f.data..f.data + s as usize) == Some(&b"V_AV1"[..]))
        });
        let Some(private) = fields.iter().find(|f| f.id == CODEC_PRIVATE) else {
            continue;
        };
        if !is_av1 {
            continue;
        }
        let Some(av1c) = private
            .size
            .and_then(|s| body.get(private.data..private.data + s as usize))
        else {
            continue;
        };
        let Some(trimmed) = crate::av1::av1c_without_frame_metadata(av1c) else {
            continue;
        };
        let Some(bytes) = shrink_element(body, private, &trimmed) else {
            continue;
        };

        let at = entry.data + private.start;
        tracks[at..at + bytes.len()].copy_from_slice(&bytes);
        changed = true;
    }
    changed
}

/// mkvmerge copies the metadata OBUs in front of the first frame into av1C, HDR10+ and
/// Dolby Vision included. Returns whether anything was removed.
pub fn trim_av1_codec_private(path: &Path) -> Result<bool> {
    let mut f = File::options()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    let file_len = f.metadata()?.len();

    // Enough for any element header: a 4-byte ID and an 8-byte size.
    let mut head = [0u8; 12];
    let mut read_header = |f: &mut File, pos: u64| -> Result<Element> {
        f.seek(SeekFrom::Start(pos))?;
        let n = f.read(&mut head)?;
        read_element(&head[..n], 0).with_context(|| format!("no EBML element at byte {pos}"))
    };

    let ebml = read_header(&mut f, 0)?;
    ensure!(
        ebml.id == EBML_HEADER,
        "{} is not a Matroska file",
        path.display()
    );
    let segment_pos = ebml.data as u64 + ebml.size.context("EBML header of unknown size")?;
    let segment = read_header(&mut f, segment_pos)?;
    ensure!(segment.id == SEGMENT, "no Segment after the EBML header");
    let segment_data = segment_pos + segment.data as u64;
    let segment_end = segment.size.map_or(file_len, |s| segment_data + s);

    let mut pos = segment_data;
    while pos < segment_end {
        let el = read_header(&mut f, pos)?;
        if el.id == CLUSTER {
            break;
        }
        let size = el
            .size
            .context("top-level element of unknown size before the first cluster")?;
        let data_pos = pos + el.data as u64;
        // A truncated file would otherwise allocate whatever its size field claims.
        ensure!(
            data_pos
                .checked_add(size)
                .is_some_and(|end| end <= file_len),
            "element at byte {pos} runs past the end of {}",
            path.display()
        );
        if el.id == TRACKS {
            let mut tracks = vec![0u8; usize::try_from(size)?];
            f.seek(SeekFrom::Start(data_pos))?;
            f.read_exact(&mut tracks)?;
            if !trim_tracks(&mut tracks) {
                return Ok(false);
            }
            f.seek(SeekFrom::Start(data_pos))?;
            f.write_all(&tracks)?;
            f.sync_all()?;
            return Ok(true);
        }
        pos += el.data as u64 + size;
    }
    Ok(false)
}

/// Where the Segment's size says the file ends; None for another format or an unknown size.
pub fn segment_end(f: &mut File) -> std::io::Result<Option<u64>> {
    let mut head = [0u8; 12];
    let mut element_at = |f: &mut File, pos: u64, id: u64| -> std::io::Result<Option<Element>> {
        f.seek(SeekFrom::Start(pos))?;
        let n = f.read(&mut head)?;
        Ok(read_element(&head[..n], 0).filter(|el| el.id == id))
    };
    let Some(ebml) = element_at(f, 0, EBML_HEADER)? else {
        return Ok(None);
    };
    let Some(segment_pos) = ebml.size.and_then(|s| s.checked_add(ebml.data as u64)) else {
        return Ok(None);
    };
    let Some(segment) = element_at(f, segment_pos, SEGMENT)? else {
        return Ok(None);
    };
    Ok(segment
        .size
        .and_then(|s| s.checked_add(segment_pos + segment.data as u64)))
}

/// The tracks whose codec never has a run of zeros in its frames.
fn escaped_video(tracks: &[u8]) -> Vec<u64> {
    let field = |body: &[u8], id: u64| -> Option<Vec<u8>> {
        let el = children(body).into_iter().find(|f| f.id == id)?;
        let len = usize::try_from(el.size?).ok()?;
        body.get(el.data..el.data + len).map(<[u8]>::to_vec)
    };
    children(tracks)
        .iter()
        .filter(|entry| entry.id == TRACK_ENTRY)
        .filter_map(|entry| {
            let len = usize::try_from(entry.size?).ok()?;
            let body = &tracks[entry.data..entry.data + len];
            let codec = field(body, CODEC_ID)?;
            let number = field(body, TRACK_NUMBER)?;
            let escaped = [&b"V_MPEG4/ISO/AVC"[..], b"V_MPEGH/ISO/HEVC"];
            escaped
                .contains(&codec.as_slice())
                .then(|| number.iter().fold(0, |v, &b| v << 8 | u64::from(b)))
        })
        .collect()
}

/// Whether an element header in the Segment reads as zeros or an H.264 or HEVC frame has a gap, skipping the Clusters that end before `at`; None for another format.
pub fn zero_header(f: &mut File, at: u64, len: u64) -> std::io::Result<Option<bool>> {
    let mut head = [0u8; 12];
    let mut element_at = |f: &mut File, pos: u64| -> std::io::Result<(bool, Option<Element>)> {
        f.seek(SeekFrom::Start(pos))?;
        let n = f.read(&mut head)?;
        Ok((
            head[..n].iter().all(|&b| b == 0),
            read_element(&head[..n], 0),
        ))
    };
    let Some(ebml) = element_at(f, 0)?.1.filter(|el| el.id == EBML_HEADER) else {
        return Ok(None);
    };
    let Some(segment_pos) = ebml.size.and_then(|s| s.checked_add(ebml.data as u64)) else {
        return Ok(None);
    };
    let Some(segment) = element_at(f, segment_pos)?.1.filter(|el| el.id == SEGMENT) else {
        return Ok(None);
    };
    let mut pos = segment_pos + segment.data as u64;
    let end = segment
        .size
        .and_then(|s| s.checked_add(pos))
        .map_or(len, |end| end.min(len));
    let mut escaped = Vec::new();
    while pos < end {
        let (zeros, el) = element_at(f, pos)?;
        let Some(el) = el else {
            return Ok(Some(zeros));
        };
        let data = pos + el.data as u64;
        let el_end = el.size.and_then(|s| s.checked_add(data));
        if let Some(size) = el.size.filter(|&s| el.id == TRACKS && s <= 64 << 20) {
            f.seek(SeekFrom::Start(data))?;
            let mut tracks = Vec::new();
            f.take(size).read_to_end(&mut tracks)?;
            escaped = escaped_video(&tracks);
        }
        if let Some(e) = el_end.filter(|_| matches!(el.id, SIMPLE_BLOCK | BLOCK)) {
            let mut number = [0u8; 8];
            f.seek(SeekFrom::Start(data))?;
            let n = f.read(&mut number)?;
            let track = vint_len(number[0]).filter(|&len| len <= n).map(|len| {
                let mask = 0xFFu8.checked_shr(len as u32).unwrap_or(0);
                number[1..len]
                    .iter()
                    .fold(u64::from(number[0] & mask), |v, &b| v << 8 | u64::from(b))
            });
            if track.is_some_and(|t| escaped.contains(&t))
                && crate::container::gap_in(f, data, e.min(len))
            {
                return Ok(Some(true));
            }
        }
        pos = match el_end {
            _ if el.id == BLOCK_GROUP => data,
            _ if el.id == CLUSTER && el_end.is_none_or(|e| e > at) => data,
            Some(e) => e,
            None => return Ok(Some(false)),
        };
    }
    Ok(Some(false))
}

#[cfg(test)]
mod tests;
