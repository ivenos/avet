use std::io::{Read, Write};

use super::error::{Error, Result};
use super::ffi;

const VIDEO: u8 = ffi::AVMEDIA_TYPE_VIDEO as u8;
const AUDIO: u8 = ffi::AVMEDIA_TYPE_AUDIO as u8;
const SUBTITLE: u8 = ffi::AVMEDIA_TYPE_SUBTITLE as u8;

/// What [`Track::finish`] has to know about the file besides the packets.
#[derive(Debug, Clone, Copy, Default)]
pub struct Traits {
    pub is_mpeg: bool,
    pub hides_fields: bool,
    /// Packets carry a picture order count.
    pub counts_pictures: bool,
    /// The count can start over at a picture that is no key frame.
    pub resets_count: bool,
    /// The types of the pictures alone tell their order, whatever the timestamps say.
    pub orders_by_type: bool,
    pub wrap_bits: i32,
    pub reorder_depth: i32,
}

/// One packet of the track, in the order the frames are shown once the track is finished.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Entry {
    pub pts: i64,
    pub original_pts: i64,
    pub file_pos: i64,
    /// `entries[entries[n].nth_decoded]` is the n-th packet in decoding order.
    pub nth_decoded: usize,
    pub decode_position: usize,
    pub repeat_pict: i32,
    pub key: bool,
    pub hidden: bool,
    pub second_field: bool,
    /// Used while indexing only, the index file has none of these.
    pub dts: i64,
    pub picture_type: ffi::AVPictureType,
    /// The picture order count of H.264 and HEVC.
    pub picture_order: i32,
    /// Left out by an edit list, but decoded.
    pub discarded: bool,
    pub whole_frame: bool,
    /// The packet only says that the picture stays as it is.
    pub placeholder: bool,
}

impl Entry {
    /// No frame of its own comes out of the decoder for this packet.
    pub fn is_skipped(&self) -> bool {
        self.hidden || self.second_field
    }

    pub fn is_b_frame(&self) -> bool {
        matches!(
            self.picture_type,
            ffi::AV_PICTURE_TYPE_B | ffi::AV_PICTURE_TYPE_BI
        )
    }

    /// The decoder returns no frame for it, or not at once after a seek to it: a P-frame marked as
    /// a key frame starts an intra refresh.
    fn is_left_out(&self) -> bool {
        self.placeholder || self.key && self.picture_type == ffi::AV_PICTURE_TYPE_P
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PacketSize {
    pub pts: Option<i64>,
    pub size: u64,
    pub discarded: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Track {
    pub kind: u8,
    /// Milliseconds per timestamp unit, as a fraction.
    pub time_base: (i64, i64),
    pub last_duration: i64,
    pub reorder_depth: i32,
    pub uses_dts: bool,
    pub has_timestamps: bool,
    pub discontinuous: bool,
    pub misread_by_ffms2: bool,
    /// The timestamps jump back, as where clips were joined byte by byte.
    pub jumps_back: bool,
    /// The decoder returns each field as a frame, known only right after indexing.
    pub has_lone_fields: bool,
    /// Every packet of a video track in the order of the file, known only right after indexing.
    pub packets: Vec<PacketSize>,
    pub entries: Vec<Entry>,
    /// The entry of each frame that is shown.
    pub shown: Vec<usize>,
}

impl Track {
    pub fn is_video(&self) -> bool {
        self.kind == VIDEO
    }

    pub fn goes_with_video(&self) -> bool {
        self.kind == AUDIO || self.kind == SUBTITLE
    }

    pub fn finish(&mut self, traits: Traits) -> Result<()> {
        if traits.is_mpeg && self.entries.iter().any(|e| e.pts == ffi::AV_NOPTS_VALUE) {
            for e in &mut self.entries {
                e.pts = e.dts;
            }
            self.fill_missing_times();
            self.uses_dts = true;
        }
        if traits.hides_fields {
            self.hide_second_fields();
        }
        for e in &mut self.entries {
            e.original_pts = e.pts;
        }
        if self.discontinuous {
            self.undo_wraps(traits.wrap_bits);
        }
        // Some muxers end on a broken packet with timestamp 0, which would sort to the front.
        if let [first, .., before, last] = self.entries[..]
            && first.pts >= last.pts
            && before.pts > first.pts
        {
            self.entries.pop();
        }
        self.jumps_back = self.discontinuous && self.falls_by_a_second();
        if !self.is_video() {
            return Ok(());
        }

        for (i, e) in self.entries.iter_mut().enumerate() {
            e.decode_position = i;
        }
        // Timestamps that only rise are decode times on a track with B-frames.
        let are_decode_times =
            self.uses_dts || self.entries.windows(2).all(|w| w[1].pts >= w[0].pts);
        let ranks = if traits.counts_pictures {
            let ranks = self.ranks_by_count(traits.resets_count);
            let in_decoding_order = are_decode_times
                && !self.entries.iter().any(Entry::is_b_frame)
                && !self.are_unique(&ranks);
            if in_decoding_order {
                self.ranks_by_type()
            } else {
                ranks
            }
        } else {
            self.ranks_by_type()
        };
        if are_decode_times {
            self.raise_times();
        } else if self.entries.len() > 2 && self.discontinuous {
            self.join_sections(&ranks);
        } else {
            self.entries
                .sort_by_key(|e| (e.pts, ranks[e.decode_position]));
        }
        if are_decode_times {
            let times: Vec<_> = self.entries.iter().map(|e| e.pts).collect();
            self.entries.sort_by_key(|e| ranks[e.decode_position]);
            for (e, time) in self.entries.iter_mut().zip(times) {
                e.pts = time;
            }
        } else if traits.orders_by_type || traits.counts_pictures && self.are_unique(&ranks) {
            self.reorder_shown(&ranks);
        }
        for i in 0..self.entries.len() {
            let position = self.entries[i].decode_position;
            self.entries[position].nth_decoded = i;
        }

        self.list_shown();
        if self.last_duration == 0
            && let [.., before, last] = self.shown[..]
        {
            self.last_duration = self.entries[last]
                .pts
                .wrapping_sub(self.entries[before].pts);
        }
        // Depending on its version, FFmpeg leaves has_b_frames at 0 for some streams that have them.
        self.reorder_depth = match traits.reorder_depth {
            0 => i32::from(self.entries.iter().any(Entry::is_b_frame)),
            depth => depth,
        };
        // After a seek to a key frame it looks up the packet by its timestamp, where any below 0
        // means none, and takes the first frame out to be that packet's.
        // Without a timestamp of its own, as Matroska leaves the pictures ahead of a cut's first key frame, a packet is not found either.
        self.misread_by_ffms2 = !self.has_timestamps
            || self.entries.iter().any(|e| {
                e.pts != e.original_pts || e.is_left_out() || e.key && !e.hidden && e.pts < 0
            });
        Ok(())
    }

    fn fill_missing_times(&mut self) {
        let step = self.last_duration.max(1);
        let known = |e: &Entry| e.pts != ffi::AV_NOPTS_VALUE;
        let Some(first) = self.entries.iter().position(known) else {
            for (i, e) in self.entries.iter_mut().enumerate() {
                e.pts = i as i64 * step;
            }
            return;
        };
        for i in (0..first).rev() {
            self.entries[i].pts = self.entries[i + 1].pts.wrapping_sub(step);
        }
        for i in first + 1..self.entries.len() {
            if !known(&self.entries[i]) {
                self.entries[i].pts = self.entries[i - 1].pts.wrapping_add(step);
            }
        }
    }

    /// MPEG timestamps have 33 bits and start over after 26.5 hours.
    fn undo_wraps(&mut self, bits: i32) {
        let (num, den) = self.time_base;
        if !(1..63).contains(&bits) || num <= 0 {
            return;
        }
        let range = 1i64 << bits;
        let minute = 60_000 * den / num;
        let wraps =
            |from: i64, to: i64| (to.wrapping_sub(from) as f64 / range as f64).round() as i64;

        let mut offset = 0;
        let mut last = None;
        for e in &mut self.entries {
            let time = if e.dts == ffi::AV_NOPTS_VALUE {
                e.pts
            } else {
                e.dts
            };
            let mut now = time.wrapping_add(offset);
            if let Some(last) = last {
                let shift = wraps(now, last) * range;
                if shift != 0 && now.wrapping_add(shift).abs_diff(last) < minute as u64 {
                    offset += shift;
                    now += shift;
                }
            }
            e.pts = e.pts.wrapping_add(offset);
            e.pts = e.pts.wrapping_add(wraps(e.pts, now) * range);
            last = Some(now);
        }
    }

    /// Reordered frames lie closer together than that, except across a gap in the picture, where the decode times still rise.
    fn falls_by_a_second(&self) -> bool {
        let (num, den) = self.time_base;
        let shown = self.entries.iter().filter(|e| !e.is_skipped());
        let in_decoding_order =
            |before: &Entry, now: &Entry| before.dts != ffi::AV_NOPTS_VALUE && now.dts > before.dts;
        num > 0
            && shown.clone().zip(shown.skip(1)).any(|(before, now)| {
                before.pts.wrapping_sub(now.pts) > 1000 * den / num
                    && !in_decoding_order(before, now)
            })
    }

    /// Interlaced H.264 can have a packet per field, and the second one has no position of its own.
    fn hide_second_fields(&mut self) {
        for i in 1..self.entries.len() {
            let before = self.entries[i - 1];
            let e = &mut self.entries[i];
            if before.file_pos >= 0
                && (e.file_pos == -1 || e.file_pos == before.file_pos)
                && !before.is_skipped()
                && !e.whole_frame
            {
                e.hidden = true;
            }
        }
    }

    fn raise_times(&mut self) {
        let step = self.last_duration.max(1);
        let mut shift = 0i64;
        let mut last = None;
        for e in &mut self.entries {
            e.pts = e.pts.wrapping_add(shift);
            if let Some(last) = last
                && e.pts < last
            {
                let next = step.wrapping_add(last);
                shift = shift.wrapping_add(next.wrapping_sub(e.pts));
                e.pts = next;
            }
            last = Some(e.pts);
        }
    }

    /// H.264 reorders within 16 frames, so its count falls by more than 64 only where the encoder resets it.
    fn ranks_by_count(&self, resets_count: bool) -> Vec<(usize, i32)> {
        let (mut section, mut highest) = (0, i32::MIN);
        let mut ranks: Vec<(usize, i32)> = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            if e.is_skipped()
                && !e.discarded
                && let Some(&before) = ranks.last()
            {
                ranks.push(before);
                continue;
            }
            let falls_by = i64::from(highest) - i64::from(e.picture_order);
            if resets_count && falls_by > 64 || e.key && falls_by >= 0 {
                section += 1;
                highest = e.picture_order;
            }
            highest = highest.max(e.picture_order);
            ranks.push((section, e.picture_order));
        }
        ranks
    }

    /// A damaged packet has the count of the one before it.
    fn are_unique(&self, ranks: &[(usize, i32)]) -> bool {
        let mut shown: Vec<_> = self
            .entries
            .iter()
            .filter(|e| !e.is_skipped())
            .map(|e| ranks[e.decode_position])
            .collect();
        shown.sort_unstable();
        shown.windows(2).all(|w| w[0] != w[1])
    }

    /// Moves the frames alone, as an edit list hides packets with times between theirs.
    fn reorder_shown(&mut self, ranks: &[(usize, i32)]) {
        self.list_shown();
        let mut frames: Vec<_> = self.shown.iter().map(|&i| self.entries[i]).collect();
        frames.sort_by_key(|e| ranks[e.decode_position]);
        let times: Vec<_> = self.shown.iter().map(|&i| self.entries[i].pts).collect();
        for ((&i, frame), pts) in self.shown.iter().zip(frames).zip(times) {
            self.entries[i] = Entry { pts, ..frame };
        }
    }

    /// Any other frame than a B-frame is shown once the next such frame is decoded.
    fn ranks_by_type(&self) -> Vec<(usize, i32)> {
        let mut references = 0;
        let mut ranks: Vec<(usize, i32)> = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            let rank = match ranks.last() {
                Some(&before) if e.is_skipped() => before,
                _ if e.is_b_frame() => (references, 0),
                _ => {
                    references += 1;
                    (references, 1)
                }
            };
            ranks.push(rank);
        }
        ranks
    }

    /// Sorts each stretch between two timestamp jumps on its own and lines them up.
    fn join_sections(&mut self, ranks: &[(usize, i32)]) {
        let e = &mut self.entries;
        // About 16 frames, the most a decoder reorders.
        let jump = e[1]
            .pts
            .wrapping_sub(e[0].pts)
            .wrapping_abs()
            .wrapping_mul(16);
        let mut starts = vec![0];
        let mut last = e[0].pts;
        let mut i = 0;
        while i < e.len() {
            // libavformat can guess the time of a second field wrong.
            if e[i].is_skipped() {
                i += 1;
                continue;
            }
            if e[i].pts < last && last.wrapping_sub(e[i].pts) > jump && i + 1 < e.len() {
                starts.push(i);
                // A section is at least two frames long.
                i += 1;
            }
            last = e[i].pts;
            i += 1;
        }
        starts.push(e.len());

        for section in starts.windows(2) {
            e[section[0]..section[1]].sort_by_key(|e| (e.pts, ranks[e.decode_position]));
        }
        for section in starts[1..].windows(2) {
            let (start, end) = (section[0], section[1]);
            let duration = e[start + 1].pts.wrapping_sub(e[start].pts);
            let shift = e[start - 1]
                .pts
                .wrapping_add(duration)
                .wrapping_sub(e[start].pts);
            for e in &mut e[start..end] {
                e.pts = e.pts.wrapping_add(shift);
            }
        }
    }

    fn list_shown(&mut self) {
        self.shown = (0..self.entries.len())
            .filter(|&i| !self.entries[i].is_skipped())
            .collect();
    }

    /// The place in decoding order of the packet at a position in the file or, where a packet has
    /// none, with a timestamp.
    pub fn find_packet(
        &self,
        file_pos: i64,
        time: i64,
        key: bool,
        discarded: bool,
    ) -> Option<usize> {
        let fits = |e: &&Entry| {
            (key || !e.key)
                && if file_pos >= 0 {
                    e.file_pos == file_pos
                } else {
                    e.file_pos < 0 && e.original_pts == time
                }
        };
        // Two fields can share a position, and an edit list can read a packet twice.
        self.entries
            .iter()
            .filter(fits)
            .min_by_key(|e| {
                (
                    e.original_pts != time,
                    e.hidden != discarded,
                    e.decode_position,
                )
            })
            .map(|e| e.decode_position)
    }

    /// The entry of the frame that the n-th packet in decoding order belongs to.
    pub fn frame_of_packet(&self, n: usize) -> Option<usize> {
        let decoded = |n: usize| self.entries.get(n).map(|e| e.nth_decoded);
        let entry = decoded(n)?;
        if !self.entries[entry].is_skipped() {
            return Some(entry);
        }
        decoded(n.checked_sub(1)?).filter(|&before| !self.entries[before].is_skipped())
    }

    /// Where the last key frame before a place in decoding order is, or the start.
    pub fn earlier_key_frame(&self, position: usize) -> usize {
        let e = &self.entries;
        (0..position.min(e.len()))
            .rev()
            .find(|&n| e[e[n].nth_decoded].key)
            .unwrap_or(0)
    }

    /// Where the last key frame is that is decoded no later and shown no later than entry `n`.
    pub fn key_frame_before(&self, n: usize) -> usize {
        let e = &self.entries;
        let n = n.min(e.len() - 1);
        let mut position = e[n].decode_position;
        while position > 0 {
            let candidate = &e[e[position].nth_decoded];
            if candidate.key && candidate.pts <= e[n].pts {
                break;
            }
            position -= 1;
        }
        position
    }

    pub fn write(&self, out: &mut impl Write) -> std::io::Result<()> {
        out.write_all(&[self.kind])?;
        out.write_all(&self.time_base.0.to_le_bytes())?;
        out.write_all(&self.time_base.1.to_le_bytes())?;
        out.write_all(&self.last_duration.to_le_bytes())?;
        out.write_all(&self.reorder_depth.to_le_bytes())?;
        out.write_all(&[
            self.uses_dts.into(),
            self.has_timestamps.into(),
            self.discontinuous.into(),
        ])?;
        out.write_all(&(self.entries.len() as u64).to_le_bytes())?;

        let mut before = Entry::default();
        for e in &self.entries {
            let step = |now: usize, before: usize| {
                (now as u64).wrapping_sub(before as u64).wrapping_sub(1)
            };
            out.write_all(&e.pts.wrapping_sub(before.pts).to_le_bytes())?;
            let original = e.original_pts.wrapping_sub(before.original_pts);
            out.write_all(&original.to_le_bytes())?;
            out.write_all(&[e.key.into()])?;
            out.write_all(&e.file_pos.wrapping_sub(before.file_pos).to_le_bytes())?;
            out.write_all(&[e.hidden.into()])?;
            out.write_all(&step(e.nth_decoded, before.nth_decoded).to_le_bytes())?;
            out.write_all(&step(e.decode_position, before.decode_position).to_le_bytes())?;
            out.write_all(&e.repeat_pict.to_le_bytes())?;
            out.write_all(&[e.second_field.into()])?;
            before = *e;
        }
        Ok(())
    }

    pub fn read(input: &mut impl Read) -> Result<Self> {
        let mut r = Fields(input);
        let mut track = Track {
            kind: r.u8()?,
            time_base: (r.i64()?, r.i64()?),
            last_duration: r.i64()?,
            reorder_depth: r.i32()?,
            uses_dts: r.bool()?,
            has_timestamps: r.bool()?,
            discontinuous: r.bool()?,
            ..Track::default()
        };
        let count = r.i64()? as u64;

        let mut before = Entry::default();
        for _ in 0..count {
            let mut e = Entry {
                pts: r.i64()?.wrapping_add(before.pts),
                original_pts: r.i64()?.wrapping_add(before.original_pts),
                key: r.bool()?,
                file_pos: r.i64()?.wrapping_add(before.file_pos),
                hidden: r.bool()?,
                ..Entry::default()
            };
            if track.kind == AUDIO {
                r.i32()?;
            } else if track.is_video() {
                let step = |by: i64, before: usize| {
                    (by as u64).wrapping_add(before as u64).wrapping_add(1) as usize
                };
                e.nth_decoded = step(r.i64()?, before.nth_decoded);
                e.decode_position = step(r.i64()?, before.decode_position);
                e.repeat_pict = r.i32()?;
                e.second_field = r.bool()?;
            }
            track.entries.push(e);
            before = e;
        }
        if track.is_video() {
            let e = &track.entries;
            let consistent = e.iter().enumerate().all(|(i, entry)| {
                e.get(entry.decode_position)
                    .is_some_and(|decoded| decoded.nth_decoded == i)
            });
            if !consistent {
                return Err(Error::Index("the index file is damaged".to_string()));
            }
            track.list_shown();
        }
        Ok(track)
    }
}

/// Little-endian fields, as FFMS2 writes them on every platform it is built for.
pub struct Fields<'a, R>(pub &'a mut R);

impl<R: Read> Fields<'_, R> {
    pub fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0; N];
        self.0
            .read_exact(&mut out)
            .map_err(super::error::io("read the index file"))?;
        Ok(out)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes::<1>()?[0])
    }

    pub fn bool(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }

    pub fn u16(&mut self) -> Result<u16> {
        self.bytes().map(u16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Result<u32> {
        self.bytes().map(u32::from_le_bytes)
    }

    pub fn i32(&mut self) -> Result<i32> {
        self.bytes().map(i32::from_le_bytes)
    }

    pub fn i64(&mut self) -> Result<i64> {
        self.bytes().map(i64::from_le_bytes)
    }
}

#[cfg(test)]
mod tests;
