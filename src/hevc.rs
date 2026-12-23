use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::ext::external_bin;

const NAL_SEI_PREFIX: u8 = 39;
const NAL_SEI_SUFFIX: u8 = 40;
const SEI_USER_DATA_REGISTERED_ITU_T_T35: u32 = 4;
use crate::hdr::HDR10PLUS_T35_HEADER;

/// ST 2094-40 from application_version on, for every frame in display order.
pub type Hdr10PlusFrames = Arc<Vec<Option<Arc<[u8]>>>>;

fn remove_emulation_prevention(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

fn hdr10plus_in_sei(nal_payload: &[u8]) -> Option<Vec<u8>> {
    let rbsp = remove_emulation_prevention(nal_payload);
    let mut pos = 0;
    let read_value = |pos: &mut usize| -> Option<u32> {
        let mut value = 0u32;
        loop {
            let b = *rbsp.get(*pos)?;
            *pos += 1;
            // H.265 does not cap the ff_byte run, so the sum can leave u32.
            value = value.checked_add(u32::from(b))?;
            if b != 0xFF {
                return Some(value);
            }
        }
    };
    while pos < rbsp.len() && rbsp[pos..] != [0x80] {
        let payload_type = read_value(&mut pos)?;
        let size = read_value(&mut pos)? as usize;
        let payload = rbsp.get(pos..pos + size)?;
        if payload_type == SEI_USER_DATA_REGISTERED_ITU_T_T35
            && payload.starts_with(&HDR10PLUS_T35_HEADER)
        {
            return Some(payload[HDR10PLUS_T35_HEADER.len()..].to_vec());
        }
        pos += size;
    }
    None
}

#[derive(Default)]
struct AccessUnits {
    hdr10plus: Vec<Option<Vec<u8>>>,
    pending: Option<Vec<u8>>,
}

impl AccessUnits {
    fn nal(&mut self, nal: &[u8]) {
        let &[h0, h1, ..] = nal else { return };
        if (h0 & 0x01) != 0 || (h1 >> 3) != 0 {
            return;
        }
        match (h0 >> 1) & 0x3F {
            // A VCL NAL with first_slice_segment_in_pic_flag starts the next picture.
            0..=31 if nal.get(2).is_some_and(|b| b & 0x80 != 0) => {
                self.hdr10plus.push(self.pending.take());
            }
            NAL_SEI_PREFIX => {
                if let Some(m) = hdr10plus_in_sei(&nal[2..]) {
                    self.pending = Some(m);
                }
            }
            NAL_SEI_SUFFIX => {
                if let (Some(m), Some(last)) =
                    (hdr10plus_in_sei(&nal[2..]), self.hdr10plus.last_mut())
                {
                    *last = Some(m);
                }
            }
            _ => {}
        }
    }
}

/// Index just past the next `00 00 01` at or after `from`.
fn next_start_code(buf: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 3 <= buf.len() {
        let one = buf[i + 2..].iter().position(|&b| b == 1)? + i + 2;
        if one >= 2 && buf[one - 1] == 0 && buf[one - 2] == 0 && one - 2 >= from {
            return Some(one + 1);
        }
        i = one - 1;
    }
    None
}

/// HDR10+ of each access unit in decode order, from an Annex B stream.
fn hdr10plus_by_access_unit(mut r: impl Read) -> Result<Vec<Option<Vec<u8>>>> {
    let mut units = AccessUnits::default();
    let mut buf = Vec::new();
    let mut read = vec![0u8; 1 << 20];
    let mut nal_start: Option<usize> = None;
    let mut scan_from = 0;
    loop {
        let n = r.read(&mut read).context("read the HEVC stream")?;
        buf.extend_from_slice(&read[..n]);
        while let Some(next) = next_start_code(&buf, scan_from) {
            if let Some(start) = nal_start {
                let mut end = next - 3;
                while end > start && buf[end - 1] == 0 {
                    end -= 1;
                }
                units.nal(&buf[start..end]);
            }
            nal_start = Some(next);
            scan_from = next;
        }
        if n == 0 {
            if let Some(start) = nal_start {
                units.nal(&buf[start..]);
            }
            return Ok(units.hdr10plus);
        }
        let keep_from = nal_start
            .unwrap_or(buf.len())
            .min(buf.len().saturating_sub(2));
        buf.drain(..keep_from);
        nal_start = nal_start.map(|s| s - keep_from);
        scan_from = buf.len().saturating_sub(2).max(nal_start.unwrap_or(0));
    }
}

#[derive(Deserialize)]
struct Packet {
    pts: Option<i64>,
    #[serde(default)]
    flags: String,
}

/// Carries each message on in decode order, as a decoder playing from the start would; FFmpeg's
/// does so only until the next seek. A picture an edit list discards is no frame in the index.
fn in_display_order(
    packets: &[Packet],
    units: Vec<Option<Vec<u8>>>,
) -> Result<Vec<Option<Arc<[u8]>>>> {
    ensure!(
        packets.len() == units.len(),
        "{} video packets but {} pictures in the bitstream",
        packets.len(),
        units.len()
    );
    let pts = packets
        .iter()
        .map(|p| p.pts.context("a video packet has no timestamp"))
        .collect::<Result<Vec<_>>>()?;

    let mut current: Option<Arc<[u8]>> = None;
    let carried: Vec<Option<Arc<[u8]>>> = units
        .into_iter()
        .map(|u| {
            if let Some(m) = u {
                current = Some(Arc::from(m));
            }
            current.clone()
        })
        .collect();

    let mut order: Vec<usize> = (0..carried.len())
        .filter(|&i| !packets[i].flags.contains('D'))
        .collect();
    order.sort_by_key(|&i| pts[i]);
    Ok(order.into_iter().map(|i| carried[i].clone()).collect())
}

fn video_packets(source: &Path) -> Result<Vec<Packet>> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        packets: Vec<Packet>,
    }

    let probe: Probe = crate::ext::ffprobe_json_with_timeout(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts,flags",
            "-of",
            "json",
        ],
        source,
        crate::ext::whole_file_timeout(source, 3600),
    )?;
    Ok(probe.packets)
}

fn scan(source: &Path) -> Result<Vec<Option<Arc<[u8]>>>> {
    let mut cmd = Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(source)
        // -copyinkf: a stream cut mid-GOP starts with pictures ffmpeg would drop, but ffprobe counts.
        .args([
            "-map",
            "0:v:0",
            "-c:v",
            "copy",
            "-copyinkf",
            "-bsf:v",
            "hevc_mp4toannexb",
            "-f",
            "hevc",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = crate::ext::spawn(&mut cmd, "ffmpeg to read the HEVC stream")?;
    let stdout = child.stdout.take().expect("ffmpeg stdout unavailable");
    let err = crate::ext::drain_text(child.stderr.take());

    let (pts, units) = std::thread::scope(|s| {
        let pts = s.spawn(|| video_packets(source));
        let units = hdr10plus_by_access_unit(BufReader::new(stdout));
        (pts.join(), units)
    });
    let err = err.join().unwrap_or_default();

    let status = child.wait().context("wait for ffmpeg")?;
    // The reader first: one that gave up closed the pipe, and ffmpeg's SIGPIPE is only the echo.
    let units = units.context("read the HDR10+ messages")?;
    let pts = pts.map_err(|_| anyhow::anyhow!("packet probe panicked"))??;
    if !status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg reading the HEVC stream",
            status,
            &err,
        ));
    }
    in_display_order(&pts, units)
}

#[derive(Serialize, Deserialize)]
struct Cache {
    messages: Vec<String>,
    frames: Vec<Option<usize>>,
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn save(frames: &[Option<Arc<[u8]>>], path: &Path) -> Result<()> {
    let mut cache = Cache {
        messages: Vec::new(),
        frames: Vec::with_capacity(frames.len()),
    };
    let mut last: Option<&Arc<[u8]>> = None;
    for frame in frames {
        cache.frames.push(frame.as_ref().map(|m| {
            if !last.is_some_and(|l| Arc::ptr_eq(l, m)) {
                cache.messages.push(to_hex(m));
                last = Some(m);
            }
            cache.messages.len() - 1
        }));
    }
    crate::resume::write_json_atomic(path, &cache)
}

fn load(path: &Path) -> Result<Vec<Option<Arc<[u8]>>>> {
    let raw = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let cache: Cache =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
    let messages = cache
        .messages
        .iter()
        .map(|m| from_hex(m).map(Arc::<[u8]>::from).context("invalid hex"))
        .collect::<Result<Vec<_>>>()?;
    cache
        .frames
        .into_iter()
        .map(|f| {
            f.map(|i| {
                messages
                    .get(i)
                    .cloned()
                    .context("message index out of range")
            })
            .transpose()
        })
        .collect()
}

/// HDR10+ per frame from the bitstream, cached at `cache` since it reads the whole file.
pub fn hdr10plus_frames(source: &Path, cache: &Path) -> Result<Hdr10PlusFrames> {
    if cache.exists() {
        match load(cache) {
            Ok(frames) => return Ok(Arc::new(frames)),
            Err(e) if crate::job::is_transient(&e) => return Err(e),
            Err(e) => tracing::warn!("{e:#} - reading HDR10+ from the bitstream again"),
        }
    }
    let frames = scan(source)?;
    save(&frames, cache)?;
    Ok(Arc::new(frames))
}

#[cfg(test)]
mod tests;
