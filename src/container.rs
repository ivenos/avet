use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::path::Path;

/// Fewer than a copier that sets the full size first leaves behind.
const ZEROS: usize = 64 << 10;

const FIRST_BOXES: [&[u8; 4]; 7] = [
    b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot",
];

const PARENT_BOXES: [&[u8; 4]; 8] = [
    b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts", b"moof", b"traf",
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unfinished {
    Gaps,
    Zeros,
    Short,
}

impl Unfinished {
    pub fn reason(self) -> &'static str {
        match self {
            Unfinished::Gaps => "has gaps no data was written to",
            Unfinished::Zeros => "ends in zeros",
            Unfinished::Short => "ends before its container says",
        }
    }
}

/// Why a file that has stopped growing still looks like a copy in progress.
pub fn unfinished(path: &Path) -> std::io::Result<Option<Unfinished>> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    if ends_in_zeros(&mut f, len)? {
        return Ok(Some(Unfinished::Zeros));
    }
    let declared = match crate::mkv::segment_end(&mut f)? {
        Some(end) => Some(end),
        None => match box_end(&mut f, len)? {
            Some(end) => Some(end),
            None => riff_end(&mut f, len)?,
        },
    };
    if declared.is_some_and(|end| end > len) {
        return Ok(Some(Unfinished::Short));
    }
    Ok(first_gap(&f, len).map(|_| Unfinished::Gaps))
}

/// Whether the gaps of a file or the zeros it ends in stand where its container keeps data, rather than in padding or past its end.
pub fn zeros_in_data(path: &Path) -> std::io::Result<bool> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let Some(at) = [first_gap(&f, len), len.checked_sub(ZEROS as u64)]
        .into_iter()
        .flatten()
        .min()
    else {
        return Ok(false);
    };
    if let Some(cut) = crate::mkv::zero_header(&mut f, at, len)? {
        return Ok(cut);
    }
    if let Some(cut) = box_zeros(&mut f, at, len)? {
        return Ok(cut);
    }
    if let Some(cut) = riff_zeros(&mut f, at, len)? {
        return Ok(cut);
    }
    transport_stream(&mut f)
}

/// Where the first gap of a sparse file starts, as a torrent client leaves them or a copy with `--sparse` makes of zeros.
fn first_gap(f: &File, len: u64) -> Option<u64> {
    next_gap(f, 0).filter(|&hole| hole < len)
}

fn next_gap(f: &File, from: u64) -> Option<u64> {
    let from = i64::try_from(from).ok()?;
    let hole = unsafe { libc::lseek(f.as_raw_fd(), from, libc::SEEK_HOLE) };
    u64::try_from(hole).ok()
}

/// Whether a gap covers part of a frame. A gap in front of it can reach into the zeros its first length field starts with.
pub fn gap_in(f: &File, start: u64, end: u64) -> bool {
    next_gap(f, start + 4).is_some_and(|hole| hole < end)
}

fn ends_in_zeros(f: &mut File, len: u64) -> std::io::Result<bool> {
    let Some(start) = len.checked_sub(ZEROS as u64) else {
        return Ok(false);
    };
    let mut tail = vec![0u8; ZEROS];
    f.seek(SeekFrom::Start(start))?;
    f.read_exact(&mut tail)?;
    Ok(tail.iter().all(|&b| b == 0))
}

/// The end of the box the file stops inside, for MP4 and QuickTime.
fn box_end(f: &mut File, len: u64) -> std::io::Result<Option<u64>> {
    let mut offset = 0u64;
    while offset.saturating_add(8) <= len {
        let mut head = [0u8; 8];
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(&mut head)?;
        let kind: [u8; 4] = [head[4], head[5], head[6], head[7]];
        if offset == 0 && !FIRST_BOXES.contains(&&kind) {
            return Ok(None);
        }
        let size = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            0 => return Ok(None),
            1 if offset.saturating_add(16) <= len => {
                let mut large = [0u8; 8];
                f.read_exact(&mut large)?;
                u64::from_be_bytes(large)
            }
            1 => return Ok(None),
            n => u64::from(n),
        };
        if size < 8 {
            return Ok(None);
        }
        let end = offset.saturating_add(size);
        if end > len {
            // Bytes after the last box can read as any size; a copy cuts through the big ones.
            return Ok(matches!(&kind, b"mdat" | b"moov" | b"moof").then_some(end));
        }
        offset = end;
    }
    Ok(None)
}

/// The end of the RIFF chunk the file stops inside, for AVI and its OpenDML extensions.
fn riff_end(f: &mut File, len: u64) -> std::io::Result<Option<u64>> {
    let mut offset = 0u64;
    while offset.saturating_add(12) <= len {
        let mut head = [0u8; 12];
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(&mut head)?;
        if &head[0..4] != b"RIFF" || !matches!(&head[8..12], b"AVI " | b"AVIX") {
            return Ok(None);
        }
        let size = match u32::from_le_bytes([head[4], head[5], head[6], head[7]]) {
            // ffmpeg leaves the size unset when it writes to a pipe.
            u32::MAX => return Ok(None),
            n => u64::from(n),
        };
        let end = offset.saturating_add(8 + size + (size & 1));
        if end > len {
            return Ok(Some(end));
        }
        offset = end;
    }
    Ok(None)
}

/// For MP4 and QuickTime: a box header of zeros, an H.264 or HEVC chunk with a gap, or a video chunk that starts with zeros, from `at` on or from the last one if that is earlier, in an mdat that runs past `at`.
fn box_zeros(f: &mut File, at: u64, len: u64) -> std::io::Result<Option<bool>> {
    let mut pos = 0u64;
    let mut moov = None;
    let mut mdat_in_tail = false;
    while pos < len {
        let mut head = [0u8; 16];
        f.seek(SeekFrom::Start(pos))?;
        let n = f.read(&mut head)?;
        if head[..n].iter().all(|&b| b == 0) {
            return Ok((pos > 0).then_some(true));
        }
        if n < 8 {
            break;
        }
        let kind: [u8; 4] = [head[4], head[5], head[6], head[7]];
        if pos == 0 && !FIRST_BOXES.contains(&&kind) {
            return Ok(None);
        }
        let (header, size) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            0 => (8, len - pos),
            1 if n == 16 => (
                16,
                u64::from_be_bytes(head[8..16].try_into().unwrap_or_default()),
            ),
            1 => break,
            n => (8, u64::from(n)),
        };
        if size < header {
            break;
        }
        let end = pos.saturating_add(size);
        if &kind == b"moov" {
            moov = Some((pos + header, end));
        }
        if PARENT_BOXES.contains(&&kind) && end > at {
            pos += header;
            continue;
        }
        mdat_in_tail |= &kind == b"mdat" && end > at;
        pos = end;
    }
    if !mdat_in_tail {
        return Ok(Some(false));
    }
    let Some((start, end)) = moov.filter(|&(start, end)| end <= len && end - start <= 64 << 20)
    else {
        return Ok(Some(false));
    };
    let mut body = vec![0u8; usize::try_from(end - start).unwrap_or_default()];
    f.seek(SeekFrom::Start(start))?;
    f.read_exact(&mut body)?;
    let stbl = video_samples(&body);
    let escaped = stbl.and_then(escaped_chunks).unwrap_or_default();
    if escaped
        .iter()
        .any(|&(start, end)| end > at && gap_in(f, start, end.min(len)))
    {
        return Ok(Some(true));
    }
    let chunks = stbl.and_then(video_chunks).unwrap_or_default();
    let from = chunks.last().map_or(at, |&last| last.min(at));
    for chunk in chunks.into_iter().filter(|&chunk| chunk >= from) {
        if chunk.saturating_add(16) > len {
            return Ok(Some(true));
        }
        let mut first = [0u8; 16];
        f.seek(SeekFrom::Start(chunk))?;
        f.read_exact(&mut first)?;
        if first.iter().all(|&b| b == 0) {
            return Ok(Some(true));
        }
    }
    Ok(Some(false))
}

fn child_boxes(buf: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        let head = buf.get(pos..pos + 8)?;
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let body = buf.get(pos + 8..pos.checked_add(size)?)?;
        let kind = &head[4..8];
        pos += size.max(8);
        Some((kind, body))
    })
}

fn child<'a>(buf: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    child_boxes(buf)
        .find(|(k, _)| k == kind)
        .map(|(_, body)| body)
}

fn video_samples(moov: &[u8]) -> Option<&[u8]> {
    child_boxes(moov)
        .filter(|(kind, _)| kind == b"trak")
        .filter_map(|(_, trak)| child(trak, b"mdia"))
        .find(|mdia| child(mdia, b"hdlr").and_then(|h| h.get(8..12)) == Some(b"vide"))
        .and_then(|mdia| child(child(mdia, b"minf")?, b"stbl"))
}

fn be32(buf: &[u8], at: usize) -> Option<u32> {
    let bytes = buf.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

fn video_chunks(stbl: &[u8]) -> Option<Vec<u64>> {
    let (width, table) = match child(stbl, b"stco") {
        Some(stco) => (4, stco),
        None => (8, child(stbl, b"co64")?),
    };
    let count = be32(table, 4)? as usize;
    let entries = table.get(8..8 + count.checked_mul(width)?)?;
    Some(
        entries
            .chunks(width)
            .map(|entry| entry.iter().fold(0u64, |v, &b| v << 8 | u64::from(b)))
            .collect(),
    )
}

/// Start and end of each chunk of a codec that never has a run of zeros in its frames.
fn escaped_chunks(stbl: &[u8]) -> Option<Vec<(u64, u64)>> {
    let codec = child(stbl, b"stsd")?.get(12..16)?;
    let escaped: [&[u8]; 6] = [b"avc1", b"avc3", b"hvc1", b"hev1", b"dvh1", b"dvhe"];
    if !escaped.contains(&codec) {
        return None;
    }
    let (runs, sizes) = (child(stbl, b"stsc")?, child(stbl, b"stsz")?);
    let fixed = be32(sizes, 4)?;
    let run = |i: usize| Some((be32(runs, 8 + i * 12)?, be32(runs, 12 + i * 12)?));
    let (mut entry, mut sample) = (0, 0);
    let mut out = Vec::new();
    for (i, start) in video_chunks(stbl)?.into_iter().enumerate() {
        while run(entry + 1).is_some_and(|(first, _)| first as usize <= i + 1) {
            entry += 1;
        }
        let mut end = start;
        for _ in 0..run(entry)?.1 {
            let size = if fixed == 0 {
                be32(sizes, 12 + sample * 4)?
            } else {
                fixed
            };
            end = end.checked_add(u64::from(size))?;
            sample += 1;
        }
        out.push((start, end));
    }
    Some(out)
}

/// For AVI: a chunk header of zeros, walking into each RIFF and into the movi list that runs into the tail.
fn riff_zeros(f: &mut File, at: u64, len: u64) -> std::io::Result<Option<bool>> {
    let mut pos = 0u64;
    while pos < len {
        let mut head = [0u8; 12];
        f.seek(SeekFrom::Start(pos))?;
        let n = f.read(&mut head)?;
        if head[..n].iter().all(|&b| b == 0) {
            return Ok((pos > 0).then_some(true));
        }
        if pos == 0 && (n < 12 || &head[0..4] != b"RIFF" || &head[8..12] != b"AVI ") {
            return Ok(None);
        }
        if n < 8 {
            break;
        }
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
        let end = (size != u32::MAX)
            .then(|| pos.saturating_add(8 + u64::from(size) + u64::from(size & 1)));
        let movi = n == 12 && &head[0..4] == b"LIST" && &head[8..12] == b"movi";
        if &head[0..4] == b"RIFF" || movi && end.is_none_or(|end| end > at) {
            pos += 12;
            continue;
        }
        let Some(end) = end else {
            break;
        };
        pos = end;
    }
    Ok(Some(false))
}

/// MPEG-TS and M2TS packets carry a sync byte, so they never end in a run of zeros.
fn transport_stream(f: &mut File) -> std::io::Result<bool> {
    let mut head = [0u8; 400];
    f.seek(SeekFrom::Start(0))?;
    let n = f.read(&mut head)?;
    let synced = |offset: usize, stride: usize| {
        n > offset + 2 * stride && (0..3).all(|i| head[offset + i * stride] == 0x47)
    };
    Ok(synced(0, 188) || synced(4, 192))
}

#[cfg(test)]
mod tests;
