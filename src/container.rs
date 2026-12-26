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
mod tests {
    use super::*;

    const CUT: Option<Unfinished> = Some(Unfinished::Short);

    fn check(bytes: &[u8]) -> Option<Unfinished> {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("video");
        std::fs::write(&path, bytes).unwrap();
        unfinished(&path).unwrap()
    }

    fn matroska(segment_size: &[u8], body: usize) -> Vec<u8> {
        [
            vec![0x1A, 0x45, 0xDF, 0xA3, 0x83, 0x42, 0x82, 0x88],
            vec![0x18, 0x53, 0x80, 0x67],
            segment_size.to_vec(),
            vec![0xEC; body],
        ]
        .concat()
    }

    fn mp4_box(kind: &[u8; 4], body: usize) -> Vec<u8> {
        [
            &((body + 8) as u32).to_be_bytes()[..],
            kind,
            &vec![7u8; body],
        ]
        .concat()
    }

    fn riff(form: &[u8; 4], body: usize) -> Vec<u8> {
        [
            b"RIFF",
            &((body + 4) as u32).to_le_bytes()[..],
            form,
            &vec![7u8; body],
        ]
        .concat()
    }

    #[test]
    fn matroska_that_stops_before_its_segment_size_is_unfinished() {
        let size = [0x01, 0, 0, 0, 0, 0, 0, 100];
        let whole = matroska(&size, 100);
        assert_eq!(check(&whole), None);
        assert_eq!(check(&whole[..whole.len() - 1]), CUT);

        let streamed = matroska(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 100);
        assert_eq!(check(&streamed[..60]), None);
    }

    #[test]
    fn mp4_cut_inside_its_media_or_index_box_is_unfinished() {
        let whole = [
            mp4_box(b"ftyp", 16),
            mp4_box(b"moov", 200),
            mp4_box(b"mdat", 5000),
        ]
        .concat();
        assert_eq!(check(&whole), None);
        assert_eq!(check(&whole[..3000]), CUT);
        assert_eq!(check(&whole[..100]), CUT);

        let fragments = [
            mp4_box(b"ftyp", 16),
            mp4_box(b"moov", 50),
            mp4_box(b"moof", 40),
            mp4_box(b"mdat", 900),
        ]
        .concat();
        assert_eq!(check(&fragments[..100]), CUT);
        assert_eq!(check(&fragments[..150]), CUT);

        let large = [
            mp4_box(b"ftyp", 16),
            vec![0, 0, 0, 1],
            b"mdat".to_vec(),
            5016u64.to_be_bytes().to_vec(),
            vec![7u8; 1000],
        ]
        .concat();
        assert_eq!(check(&large), CUT);
    }

    #[test]
    fn bytes_after_the_last_mp4_box_or_another_format_are_no_copy_in_progress() {
        let junk = [
            mp4_box(b"ftyp", 16),
            mp4_box(b"mdat", 500),
            b"\xFF\xFF\xFF\xFFjunk".to_vec(),
        ]
        .concat();
        assert_eq!(check(&junk), None);
        let to_the_end = [
            mp4_box(b"ftyp", 16),
            vec![0, 0, 0, 0],
            b"mdat".to_vec(),
            vec![7; 500],
        ]
        .concat();
        assert_eq!(check(&to_the_end), None);

        let ts: Vec<u8> = (0..20)
            .flat_map(|_| [vec![0x47], vec![0x11; 187]].concat())
            .collect();
        assert_eq!(check(&ts), None);
    }

    #[test]
    fn avi_cut_inside_any_of_its_riff_chunks_is_unfinished() {
        let whole = [riff(b"AVI ", 301), vec![0], riff(b"AVIX", 400)].concat();
        assert_eq!(check(&whole), None);
        assert_eq!(check(&whole[..whole.len() - 1]), CUT);
        assert_eq!(check(&whole[..200]), CUT);

        let streamed = [b"RIFF".as_slice(), &[0xFF; 4], b"AVI ", &[7u8; 300]].concat();
        assert_eq!(check(&streamed), None);
    }

    #[test]
    fn a_tail_of_zeros_as_a_copier_that_sets_the_size_first_leaves_is_unfinished() {
        let data = [vec![0x47; 1000], vec![0; ZEROS]].concat();
        assert_eq!(check(&data), Some(Unfinished::Zeros));
        assert_eq!(check(&data[..data.len() - 1]), None);
        assert_eq!(check(&[vec![0x47; 1000], vec![0; 60]].concat()), None);
    }

    #[test]
    fn a_sparse_file_with_a_gap_is_unfinished() {
        use std::io::Write;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("video");
        let mut f = std::fs::File::create(&path).unwrap();
        f.set_len(1 << 20).unwrap();
        f.seek(SeekFrom::End(-4096)).unwrap();
        f.write_all(&[0x47; 4096]).unwrap();
        assert_eq!(unfinished(&path).unwrap(), Some(Unfinished::Gaps));
    }

    fn zeros_in(bytes: &[u8]) -> bool {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("video");
        std::fs::write(&path, bytes).unwrap();
        zeros_in_data(&path).unwrap()
    }

    fn zeroed_from(mut bytes: Vec<u8>, from: usize) -> Vec<u8> {
        bytes[from..].fill(0);
        bytes
    }

    fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
        [id, &[0x01], &(body.len() as u64).to_be_bytes()[1..], body].concat()
    }

    fn mkv(segment: &[u8], after: usize) -> Vec<u8> {
        [
            &[0x1A, 0x45, 0xDF, 0xA3, 0x83, 0x42, 0x82, 0x88][..],
            &element(&[0x18, 0x53, 0x80, 0x67], segment),
            &vec![0; after],
        ]
        .concat()
    }

    fn clusters(count: usize) -> Vec<u8> {
        let blocks = element(&[0xA3], &[7; 4096]).repeat(20);
        element(&[0x1F, 0x43, 0xB6, 0x75], &blocks).repeat(count)
    }

    #[test]
    fn zeros_where_a_matroska_cluster_or_block_should_start_mark_a_cut_copy() {
        let whole = mkv(&clusters(4), 0);
        assert!(!zeros_in(&whole));
        let len = whole.len();
        assert!(zeros_in(&zeroed_from(whole.clone(), len / 2)));
        assert!(zeros_in(&zeroed_from(whole, len - 70_000)));
    }

    #[test]
    fn zeros_in_matroska_padding_silence_or_after_the_segment_are_data() {
        let void = [clusters(4), element(&[0xEC], &[0; 100_000])].concat();
        assert!(!zeros_in(&mkv(&void, 0)));
        assert!(!zeros_in(&mkv(&clusters(4), 100_000)));
        let silence = element(
            &[0xA3],
            &[[0x81, 0, 0, 0x80].as_slice(), &[0; 100_000]].concat(),
        );
        let last = element(&[0x1F, 0x43, 0xB6, 0x75], &silence);
        assert!(!zeros_in(&mkv(&[clusters(4), last].concat(), 0)));
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat()
    }

    fn trak(handler: &[u8; 4], chunks: &[u32]) -> Vec<u8> {
        let hdlr = bx(b"hdlr", &[&[0; 8][..], handler, &[0; 12]].concat());
        let offsets: Vec<u8> = chunks.iter().flat_map(|c| c.to_be_bytes()).collect();
        let stco = bx(
            b"stco",
            &[
                &[0, 0, 0, 0][..],
                &(chunks.len() as u32).to_be_bytes(),
                &offsets,
            ]
            .concat(),
        );
        let minf = bx(b"minf", &bx(b"stbl", &stco));
        bx(b"trak", &bx(b"mdia", &[hdlr, minf].concat()))
    }

    fn faststart() -> (Vec<u8>, usize) {
        let ftyp = bx(b"ftyp", &[7; 16]);
        let moov_len = bx(
            b"moov",
            &[trak(b"soun", &[0]), trak(b"vide", &[0])].concat(),
        )
        .len();
        let video = ftyp.len() + moov_len + 8 + 50_000;
        let moov = bx(
            b"moov",
            &[
                trak(b"soun", &[video as u32 + 9_000]),
                trak(b"vide", &[video as u32]),
            ]
            .concat(),
        );
        let mdat = bx(
            b"mdat",
            &[vec![5; 50_000], vec![7; 4_000], vec![0; 100_000]].concat(),
        );
        ([ftyp, moov, mdat].concat(), video)
    }

    #[test]
    fn a_zeroed_box_header_or_last_video_chunk_marks_a_cut_mp4() {
        let (whole, video) = faststart();
        assert!(zeros_in(&zeroed_from(whole, video - 1_000)));

        let moov_last = [
            bx(b"ftyp", &[7; 16]),
            bx(b"mdat", &[7; 150_000]),
            bx(b"moov", &trak(b"vide", &[40])),
        ]
        .concat();
        assert!(!zeros_in(&moov_last));
        assert!(zeros_in(&zeroed_from(moov_last, 70_000)));

        let stbl = [
            bx(b"stsz", &[7; 100_000]),
            bx(b"stco", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 40]),
        ]
        .concat();
        let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &bx(b"stbl", &stbl))));
        let big_moov = [
            bx(b"ftyp", &[7; 16]),
            bx(b"mdat", &[7; 1_000]),
            bx(b"moov", &trak),
        ]
        .concat();
        assert!(!zeros_in(&big_moov));
        let len = big_moov.len();
        assert!(zeros_in(&zeroed_from(big_moov, len - 66_000)));
    }

    #[test]
    fn zeros_in_mp4_padding_or_in_audio_after_the_last_video_chunk_are_data() {
        let (whole, _) = faststart();
        assert!(!zeros_in(&whole));
        let padded = [
            bx(b"ftyp", &[7; 16]),
            bx(b"mdat", &[7; 50_000]),
            bx(b"free", &[0; 100_000]),
        ]
        .concat();
        assert!(!zeros_in(&padded));
    }

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [id, &(body.len() as u32).to_le_bytes()[..], body].concat()
    }

    fn movi() -> Vec<u8> {
        let movi = [b"movi".as_slice(), &chunk(b"00dc", &[7; 4_000]).repeat(40)].concat();
        chunk(b"LIST", &movi)
    }

    fn avi(tail: &[u8]) -> Vec<u8> {
        let body = [
            b"AVI ".as_slice(),
            &chunk(b"LIST", &[b"hdrl".as_slice(), &[7; 100]].concat()),
            &movi(),
            &chunk(b"idx1", &[7; 640]),
            tail,
        ]
        .concat();
        chunk(b"RIFF", &body)
    }

    #[test]
    fn zeros_where_avi_chunks_should_start_mark_a_cut_copy_and_junk_is_padding() {
        let whole = avi(&[]);
        assert!(!zeros_in(&whole));
        let len = whole.len();
        assert!(zeros_in(&zeroed_from(whole, len / 2)));
        assert!(!zeros_in(&avi(&chunk(b"JUNK", &[0; 100_000]))));
        let extended = [
            avi(&[]),
            chunk(b"RIFF", &[b"AVIX".as_slice(), &movi()].concat()),
        ]
        .concat();
        assert!(!zeros_in(&extended));
        let len = extended.len();
        assert!(zeros_in(&zeroed_from(extended, len - 70_000)));
    }

    #[test]
    fn a_transport_stream_never_ends_in_zeros_and_an_unknown_format_is_taken() {
        let packet = [&[0x47][..], &[7; 187]].concat();
        let ts = packet.repeat(1_000);
        assert!(zeros_in(&zeroed_from(ts, 100_000)));
        let m2ts = [&[0, 0, 0, 0][..], &packet].concat().repeat(1_000);
        assert!(zeros_in(&zeroed_from(m2ts, 100_000)));
        assert!(!zeros_in(&zeroed_from(vec![7; 200_000], 100_000)));
    }

    fn sparse(bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        use std::os::unix::fs::FileExt;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("video");
        let f = File::create(&path).unwrap();
        f.set_len(bytes.len() as u64).unwrap();
        for (i, page) in bytes.chunks(4096).enumerate() {
            if page.iter().any(|&b| b != 0) {
                f.write_all_at(page, i as u64 * 4096).unwrap();
            }
        }
        (dir, path)
    }

    fn gaps_in(bytes: &[u8]) -> bool {
        let (_dir, path) = sparse(bytes);
        assert_eq!(unfinished(&path).unwrap(), Some(Unfinished::Gaps));
        zeros_in_data(&path).unwrap()
    }

    fn zeroed(mut bytes: Vec<u8>, range: std::ops::Range<usize>) -> Vec<u8> {
        bytes[range].fill(0);
        bytes
    }

    #[test]
    fn gaps_of_a_sparse_matroska_copy_count_like_zeros() {
        let silence = element(
            &[0xA3],
            &[[0x81, 0, 0, 0x80].as_slice(), &[0; 100_000]].concat(),
        );
        let quiet = element(&[0x1F, 0x43, 0xB6, 0x75], &silence);
        let whole = mkv(&[clusters(2), quiet, clusters(2)].concat(), 0);
        assert!(!gaps_in(&whole));
        assert!(gaps_in(&zeroed(whole, 16_384..49_152)));
    }

    #[test]
    fn a_sparse_copy_that_stops_before_its_segment_size_is_cut_short() {
        let silence = element(
            &[0xA3],
            &[[0x81, 0, 0, 0x80].as_slice(), &[0; 100_000]].concat(),
        );
        let quiet = element(&[0x1F, 0x43, 0xB6, 0x75], &silence);
        let whole = mkv(&[clusters(2), quiet, clusters(2)].concat(), 0);
        let (_dir, cut) = sparse(&whole[..whole.len() - 50_000]);
        assert_eq!(unfinished(&cut).unwrap(), CUT);
    }

    #[test]
    fn a_gap_where_an_mp4_video_chunk_starts_marks_a_cut_copy() {
        let ftyp = bx(b"ftyp", &[7; 16]);
        let mdat = bx(b"mdat", &[5; 120_000]);
        let start = (ftyp.len() + 8) as u32;
        let moov = bx(
            b"moov",
            &trak(b"vide", &[start, start + 40_000, start + 80_000]),
        );
        let whole = [ftyp, mdat, moov].concat();
        assert!(!zeros_in(&whole));
        assert!(gaps_in(&zeroed(whole, 36_864..45_056)));
    }

    #[test]
    fn a_gap_in_avi_junk_is_padding() {
        let extended = [
            avi(&chunk(b"JUNK", &[0; 100_000])),
            chunk(b"RIFF", &[b"AVIX".as_slice(), &movi()].concat()),
        ]
        .concat();
        assert!(!gaps_in(&extended));
    }

    fn tracks(codec: &[u8]) -> Vec<u8> {
        let entry = [element(&[0xD7], &[1]), element(&[0x86], codec)].concat();
        element(&[0x16, 0x54, 0xAE, 0x6B], &element(&[0xAE], &entry))
    }

    #[test]
    fn a_gap_inside_an_h264_or_hevc_frame_of_a_matroska_marks_a_cut_copy() {
        let frame = |fill: u8| [&[0x81, 0, 0, 0x80][..], &[fill; 100_000]].concat();
        let cluster = |id: &[u8], block: &[u8]| {
            let block = element(id, block);
            element(&[0x1F, 0x43, 0xB6, 0x75], &block)
        };
        let group = element(&[0xA1], &frame(7));
        for (codec, cut) in [
            (&b"V_MPEG4/ISO/AVC"[..], true),
            (b"V_MPEGH/ISO/HEVC", true),
            (b"V_MPEG2", false),
            (b"A_PCM/INT/LIT", false),
        ] {
            for body in [cluster(&[0xA3], &frame(7)), cluster(&[0xA0], &group)] {
                let whole = mkv(&[tracks(codec), body, clusters(1)].concat(), 0);
                assert!(!zeros_in(&whole));
                assert_eq!(gaps_in(&zeroed(whole, 16_384..49_152)), cut);
            }
        }
    }

    #[test]
    fn a_gap_inside_an_h264_or_hevc_chunk_of_an_mp4_marks_a_cut_copy() {
        let film = |codec: &[u8; 4]| {
            let ftyp = bx(b"ftyp", &[7; 16]);
            let start = (ftyp.len() + 8) as u32;
            let mdat = [vec![5; 80_000], vec![0; 40_000], vec![5; 40_000]].concat();
            let table = |values: &[u32]| -> Vec<u8> {
                values.iter().flat_map(|v| v.to_be_bytes()).collect()
            };
            let stbl = [
                bx(
                    b"stsd",
                    &[&table(&[0, 1, 16]), &codec[..], &[0; 8]].concat(),
                ),
                bx(b"stsc", &table(&[0, 2, 1, 2, 1, 3, 1, 1])),
                bx(
                    b"stsz",
                    &table(&[0, 0, 5, 20_000, 20_000, 20_000, 20_000, 40_000]),
                ),
                bx(
                    b"stco",
                    &table(&[0, 3, start, start + 40_000, start + 120_000]),
                ),
            ]
            .concat();
            let hdlr = bx(b"hdlr", &[&[0; 8][..], b"vide", &[0; 12]].concat());
            let minf = bx(b"minf", &bx(b"stbl", &stbl));
            let trak = bx(b"trak", &bx(b"mdia", &[hdlr, minf].concat()));
            [ftyp, bx(b"mdat", &mdat), bx(b"moov", &trak)].concat()
        };
        assert!(!gaps_in(&film(b"hvc1")));
        assert!(gaps_in(&zeroed(film(b"hvc1"), 49_152..65_536)));
        assert!(gaps_in(&zeroed(film(b"avc1"), 126_976..131_072)));
        assert!(!gaps_in(&zeroed(film(b"mp4v"), 49_152..65_536)));
    }
}
