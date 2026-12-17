use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::path::Path;

/// Fewer than a copier that sets the full size first leaves behind.
const ZEROS: usize = 64 << 10;

const FIRST_BOXES: [&[u8; 4]; 7] = [
    b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot",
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
    if has_gaps(&f, len) {
        return Ok(Some(Unfinished::Gaps));
    }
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
    Ok(declared
        .is_some_and(|end| end > len)
        .then_some(Unfinished::Short))
}

/// A sparse file a writer fills out of order, as a torrent client does.
fn has_gaps(f: &File, len: u64) -> bool {
    let hole = unsafe { libc::lseek(f.as_raw_fd(), 0, libc::SEEK_HOLE) };
    u64::try_from(hole).is_ok_and(|hole| hole < len)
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

#[cfg(test)]
mod tests;
