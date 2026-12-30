use super::picture::{Blocks, STEP, covariance, fine, fraction, mean, texture_variance};
use super::shift::{Texture, between_pixels};
use super::simd::simd;
use super::spectrum::{BANDS, BLOCK, Spectrum};
use crate::ext::{drain_text, external_bin, lost_the_input, reap, spawn, tool_error};
use anyhow::{Context, Result, bail};
use rustfft::num_complex::Complex;
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

/// Windows with band energies kept per frame and plane, fewer in long scenes.
const WINDOWS: usize = 2000;
const WINDOWS_PER_SCENE: usize = 240_000;
const MOST_THREADS: usize = 12;
/// Frames per scene whose grain is told from detail by the frame before.
const PAIRS: usize = 14;
/// Blocks of a plane compared in such a frame. They overlap, so larger pictures leave out up to three of four.
const COMPARED: usize = 900;
/// Rows measured together, few enough for the processor's cache.
const BAND: usize = 128;
/// Rows around a band where its content may have been in the frame before.
const AROUND: usize = 32;
/// Pixels of a frame that are enough, and of one that is compared with the frame before.
const ENOUGH: [usize; 2] = [1_100_000, 2_200_000];

#[derive(Clone, Copy)]
pub struct Size {
    pub width: usize,
    pub height: usize,
    pub depth: u8,
}

/// What one plane of one frame shows, luma values on the 10-bit scale.
pub struct Features {
    /// Texture variance of source and encode per block, and the luma below it.
    pub source: Vec<f32>,
    pub encode: Vec<f32>,
    pub luma: Vec<f32>,
    pub columns: usize,
    pub windows: Vec<Window>,
    pub unrepeated: Option<Unrepeated>,
    /// The frame shows the picture before it again, as in a film stored at 30 or 60 fps.
    pub shown_again: bool,
    /// The outermost rows or columns of the source are black and clean, as in bars too thin to fill a block.
    pub bars: bool,
}

/// Texture variance the frame before doesn't explain, halved, at the same places of both, or NaN for blocks left out.
pub struct Unrepeated {
    pub source: Vec<f32>,
    pub encode: Vec<f32>,
}

pub struct Window {
    pub block: usize,
    pub source: [f32; BANDS],
    pub encode: [f32; BANDS],
    /// Lost texture shared with luma, and the variances of both.
    pub shared: [f32; 3],
}

pub type FrameFeatures = [Features; 3];

/// A decoded frame as ffmpeg writes it.
pub struct Picture(pub Vec<u8>);

impl Picture {
    /// The rows of a plane that belong to a band of luma rows.
    fn plane(&self, size: &Size, plane: usize, rows: &Range<usize>) -> Vec<i16> {
        let luma = size.width * size.height;
        let half = size.width.div_ceil(2);
        let chroma = half * size.height.div_ceil(2);
        let (start, end) = if plane == 0 {
            (rows.start * size.width, rows.end * size.width)
        } else {
            let from = luma + (plane - 1) * chroma;
            (
                from + rows.start / 2 * half,
                from + rows.end.div_ceil(2) * half,
            )
        };
        let length = end - start;
        if size.depth > 8 {
            wide_values(
                &self.0[start * 2..(start + length) * 2],
                fraction(size.depth),
            )
        } else {
            narrow_values(&self.0[start..start + length], fraction(size.depth))
        }
    }
}

/// Whether an edge of a frame is black without any noise.
fn has_bars(picture: &Picture, size: &Size) -> bool {
    let limit = (66u32 << size.depth >> 10) as u16;
    let black = |x: usize, y: usize| {
        let at = y * size.width + x;
        let value = if size.depth > 8 {
            u16::from_le_bytes([picture.0[2 * at], picture.0[2 * at + 1]])
        } else {
            u16::from(picture.0[at])
        };
        value <= limit
    };
    let (right, bottom) = (size.width - 1, size.height - 1);
    [0, bottom]
        .iter()
        .any(|&y| (0..size.width).all(|x| black(x, y)))
        || [0, right]
            .iter()
            .any(|&x| (0..size.height).all(|y| black(x, y)))
}

simd! {
fn wide_values(bytes: &[u8], fraction: u32) -> Vec<i16> {
    bytes.as_chunks().0.iter().map(|b| i16::from_le_bytes(*b) << fraction).collect()
}
}

simd! {
fn narrow_values(bytes: &[u8], fraction: u32) -> Vec<i16> {
    bytes.iter().map(|&b| i16::from(b) << fraction).collect()
}
}

struct Decoder {
    child: Child,
    out: ChildStdout,
    messages: Option<JoinHandle<String>>,
    frame_bytes: usize,
}

const DECODER: &str = "ffmpeg film grain decoder";

impl Decoder {
    fn open(path: &Path, size: &Size, threads: usize) -> Result<Self> {
        let format = if size.depth > 8 {
            "yuv420p10le"
        } else {
            "yuv420p"
        };
        let mut cmd = Command::new(external_bin("ffmpeg"));
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"])
            .args(["-threads", &threads.to_string()])
            .args(["-export_side_data", "film_grain", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
            .args(["-f", "rawvideo", "-pix_fmt", format, "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Self::reading(spawn(&mut cmd, DECODER)?, size)
    }

    fn reading(mut child: Child, size: &Size) -> Result<Self> {
        let messages = Some(drain_text(child.stderr.take()));
        let out = child.stdout.take().context("ffmpeg has no output")?;
        let samples =
            size.width * size.height + 2 * size.width.div_ceil(2) * size.height.div_ceil(2);
        Ok(Decoder {
            child,
            out,
            messages,
            frame_bytes: samples * if size.depth > 8 { 2 } else { 1 },
        })
    }

    fn next(&mut self, spare: &Spare) -> Result<Picture> {
        let mut bytes = spare.take(self.frame_bytes);
        self.out
            .by_ref()
            .take(self.frame_bytes as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() == self.frame_bytes {
            return Ok(Picture(bytes));
        }
        let status = self.child.wait()?;
        let messages = self
            .messages
            .take()
            .and_then(|m| m.join().ok())
            .unwrap_or_default();
        if status.success() && !lost_the_input(&messages) {
            bail!("source and encode differ in length");
        }
        Err(tool_error(DECODER, status, &messages))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        reap(&mut self.child);
    }
}

/// Memory of pictures no longer in use. Large frames cost more to get from the system than to fill.
#[derive(Default)]
struct Spare(Mutex<Vec<Vec<u8>>>);

impl Spare {
    fn take(&self, length: usize) -> Vec<u8> {
        let kept = self.0.lock().ok().and_then(|mut kept| kept.pop());
        let mut bytes = kept.unwrap_or_default();
        bytes.clear();
        bytes.reserve_exact(length);
        bytes
    }

    fn keep(&self, task: Task) {
        let (source, encode) = task.before.unzip();
        let pictures = [Some(task.source), Some(task.encode), source, encode];
        let unused = pictures.into_iter().flatten().filter_map(Arc::into_inner);
        if let Ok(mut kept) = self.0.lock() {
            kept.extend(unused.map(|picture| picture.0));
        }
    }
}

struct Task {
    index: usize,
    source: Arc<Picture>,
    encode: Arc<Picture>,
    before: Option<Pair>,
}

pub enum Source<'a> {
    File(&'a Path),
    Raw(Child),
}

pub struct Inputs<'a> {
    pub source: Source<'a>,
    pub encode: &'a Path,
    pub size: Size,
    pub frames: usize,
    pub threads: usize,
}

const SAMPLE: usize = 16;

#[derive(Clone, Copy, Default)]
struct Change {
    by: f32,
    /// Blocks that change less than their own texture, as new grain never does, and all that have any.
    alike: usize,
    blocks: usize,
    /// Both frames have noise, and neither has that of the other.
    new_noise: bool,
}

/// Fine noise of a block in both frames together, in the calmer of the two and in what sets them apart.
struct Noise {
    both: f32,
    calmer: f32,
    apart: f32,
}

/// Animation holds a drawing for two or three frames of film, each with grain of its own.
fn new_noise(mut blocks: Vec<Noise>, least: f32) -> bool {
    blocks.retain(|b| b.calmer > least);
    if blocks.len() < 16 {
        return false;
    }
    let calm = blocks.len() / 4;
    blocks.select_nth_unstable_by(calm, |a, b| a.calmer.total_cmp(&b.calmer));
    let mut shares: Vec<f32> = blocks[..=calm].iter().map(|b| b.apart / b.both).collect();
    let middle = shares.len() / 2;
    *shares.select_nth_unstable_by(middle, f32::total_cmp).1 > 0.7
}

simd! {
fn add_change(sum: &mut Change, noise: &mut Vec<Noise>, now: &[i16], before: &[i16], width: usize) {
    for x in (0..width / SAMPLE).map(|i| i * SAMPLE) {
        let (mut by, mut total, mut squares, mut texture) = (0i32, 0i32, 0f32, 0f32);
        let mut fine = [0f32; 3];
        for y in 0..SAMPLE {
            let row = y * width + x;
            let (now, before) = (&now[row..][..SAMPLE], &before[row..][..SAMPLE]);
            for (a, b) in now.iter().zip(before) {
                let d = i32::from(*a) - i32::from(*b);
                by += d.abs();
                total += d;
                squares += (d * d) as f32;
            }
            for i in 1..SAMPLE {
                let step = |line: &[i16]| i32::from(line[i]) - i32::from(line[i - 1]);
                let (a, b) = (step(now), step(before));
                texture += (a * a) as f32;
                fine[1] += (b * b) as f32;
                fine[2] += ((a - b) as f32).powi(2);
            }
        }
        fine[0] = texture;
        let differs = squares - (total as f32).powi(2) / (SAMPLE * SAMPLE) as f32;
        sum.by += by as f32;
        sum.blocks += usize::from(differs + texture > 0.0);
        sum.alike += usize::from(differs < 0.5 * texture);
        noise.push(Noise { both: fine[0] + fine[1], calmer: fine[0].min(fine[1]), apart: fine[2] });
    }
}
}

/// Whether a frame shows the picture before it again, told from how much it changes and the usual change around it.
fn shown_again(changes: &[Change], frame: usize) -> bool {
    const NEAR: usize = 8;
    const COPY: f32 = 0.25;
    let change = changes[frame];
    if frame == 0 || change.alike * 5 < change.blocks || change.new_noise {
        return false;
    }
    let before = &changes[frame.saturating_sub(NEAR).max(1)..frame];
    let after = &changes[frame + 1..(frame + 1 + NEAR).min(changes.len())];
    let around = [before, after].concat();
    // The largest change can be a flash.
    let usual = |side: &[Change]| {
        let side = if side.len() < NEAR { &around } else { side };
        let mut side: Vec<f32> = side.iter().map(|c| c.by).collect();
        side.sort_unstable_by(|a, b| b.total_cmp(a));
        side.get(1).copied().unwrap_or(0.0)
    };
    change.by < COPY * usual(before).min(usual(after))
}

type Pair = (Arc<Picture>, Arc<Picture>);

/// Lines up the frames of a scene for measuring and picks those that are compared with an earlier one.
struct Lineup {
    size: Size,
    frames: usize,
    changes: Vec<Change>,
    last: Option<Pair>,
    new: Option<Pair>,
    /// Compared frames that seemed to be shown again, each with the new one compared in its place.
    replaced: Vec<(usize, Option<usize>)>,
}

impl Lineup {
    fn new(size: Size, frames: usize) -> Self {
        Lineup {
            size,
            frames,
            changes: Vec::with_capacity(frames),
            last: None,
            new: None,
            replaced: Vec::new(),
        }
    }

    fn compared(&self, frame: usize) -> bool {
        let count = |frame| pairs_until(self.frames, frame);
        frame > 0 && count(frame) != count(frame - 1)
    }

    fn change(&self, now: &Picture, before: &Picture) -> Change {
        const EVERY: usize = 128;
        let mut change = Change::default();
        let mut noise = Vec::new();
        for top in (0..=self.size.height.saturating_sub(SAMPLE)).step_by(EVERY) {
            let rows = top..top + SAMPLE;
            let [now, before] = [now, before].map(|p| p.plane(&self.size, 0, &rows));
            add_change(&mut change, &mut noise, &now, &before, self.size.width);
        }
        // Half a step of 10 bits per pixel.
        let least = 0.5 * (SAMPLE * (SAMPLE - 1)) as f32 * 4f32.powi(fraction(10) as i32);
        change.new_noise = new_noise(noise, least);
        change
    }

    fn next(&mut self, source: Picture, encode: Picture) -> Task {
        let index = self.changes.len();
        let now = (Arc::new(source), Arc::new(encode));
        let last = self.last.replace(now.clone());
        let change = last
            .as_ref()
            .map_or_else(Change::default, |l| self.change(&now.0, &l.0));
        self.changes.push(change);
        let mut compared = self.compared(index);
        let before = if shown_again(&self.changes, index) {
            if compared {
                self.replaced.push((index, None));
            }
            last
        } else {
            for (_, by) in self.replaced.iter_mut().filter(|r| r.1.is_none()) {
                *by = Some(index);
                compared = true;
            }
            self.new.replace(now.clone())
        };
        Task {
            index,
            source: now.0,
            encode: now.1,
            before: before.filter(|_| compared),
        }
    }

    /// Marks the frames shown again, now that those after them are known, and keeps the comparisons that count.
    fn mark(&self, features: &mut [FrameFeatures]) {
        let again: Vec<bool> = (0..features.len())
            .map(|frame| shown_again(&self.changes, frame))
            .collect();
        for (frame, features) in features.iter_mut().enumerate() {
            let replaces = |r: &(usize, Option<usize>)| r.1 == Some(frame) && again[r.0];
            let counts = self.compared(frame) || self.replaced.iter().any(replaces);
            for plane in features {
                plane.shown_again = again[frame];
                if again[frame] || !counts {
                    plane.unrepeated = None;
                }
            }
        }
    }
}

/// How many of the scene's `PAIRS` frames with a predecessor are up to this one.
fn pairs_until(frames: usize, index: usize) -> usize {
    index * (frames - 1).min(PAIRS) / (frames - 1).max(1)
}

/// Goes through both videos frame by frame.
pub fn measure(inputs: Inputs) -> Result<Vec<FrameFeatures>> {
    let open = |path| Decoder::open(path, &inputs.size, inputs.threads.min(4));
    let threads = inputs.threads.clamp(1, MOST_THREADS);
    let mut source = match inputs.source {
        Source::File(path) => open(path)?,
        Source::Raw(child) => Decoder::reading(child, &inputs.size)?,
    };
    let mut encode = open(inputs.encode)?;
    let spectrum = Spectrum::new();
    let mut done: Vec<Option<FrameFeatures>> = (0..inputs.frames).map(|_| None).collect();
    let mut lineup = Lineup::new(inputs.size, inputs.frames);
    let results = Mutex::new(&mut done);
    let (send, receive) = mpsc::sync_channel::<Task>(1);
    let receive = Mutex::new(receive);
    let spare = Spare::default();
    std::thread::scope(|scope| -> Result<()> {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut scratch = Vec::new();
                loop {
                    let task = receive.lock().map(|queue| queue.recv());
                    let Ok(Ok(task)) = task else { break };
                    let features =
                        frame_features(&task, &inputs.size, inputs.frames, &spectrum, &mut scratch);
                    if let Ok(mut results) = results.lock() {
                        results[task.index] = Some(features);
                    }
                    spare.keep(task);
                }
            });
        }
        let send = send;
        for _ in 0..inputs.frames {
            if send
                .send(lineup.next(source.next(&spare)?, encode.next(&spare)?))
                .is_err()
            {
                bail!("the measurement stopped early");
            }
        }
        Ok(())
    })?;
    let mut features = done
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .context("a frame was not measured")?;
    lineup.mark(&mut features);
    Ok(features)
}

simd! {
fn halve(plane: &[i16], width: usize, height: usize) -> Vec<i16> {
    let (w, h) = (width.div_ceil(2), height.div_ceil(2));
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let top = &plane[2 * y * width..][..width];
        let bottom = &plane[(2 * y + 1).min(height - 1) * width..][..width];
        let ((top, odd_top), (bottom, odd_bottom)) = (top.as_chunks(), bottom.as_chunks());
        out.extend(top.iter().zip(bottom).map(|([a, b], [c, d])| (((a + b) >> 1) + ((c + d) >> 1)) >> 1));
        if let ([a], [b]) = (odd_top, odd_bottom) {
            out.push((a + b) >> 1);
        }
    }
    out
}
}

simd! {
fn apart(a: &[i16], b: &[i16]) -> Vec<i16> {
    a.iter().zip(b).map(|(a, b)| a - b).collect()
}
}

/// Bands of rows to measure in a frame. Large pictures have more grain than it takes, so the frames take turns.
fn bands(size: &Size, turn: usize, enough: usize) -> Vec<Range<usize>> {
    if size.height < 2 * BAND {
        return vec![0..size.height];
    }
    let count = (size.height + BAND / 2) / BAND;
    let every = (size.width * size.height).div_ceil(enough).min(count);
    (0..count)
        .filter(|band| (band + turn).is_multiple_of(every))
        .map(|band| band * BAND..((band + 1) * BAND).min(size.height))
        .collect()
}

fn frame_features(
    task: &Task,
    size: &Size,
    frames: usize,
    spectrum: &Spectrum,
    scratch: &mut Vec<Complex<f32>>,
) -> FrameFeatures {
    let most = (WINDOWS_PER_SCENE / frames).clamp(300, WINDOWS);
    let bands = if task.before.is_some() {
        bands(size, pairs_until(frames, task.index), ENOUGH[1])
    } else {
        bands(size, task.index, ENOUGH[0])
    };
    let pixels = size.width * bands.iter().map(Range::len).sum::<usize>();
    let every = [1, 4].map(|share| (pixels / share / (STEP * STEP) / COMPARED).clamp(1, 4));
    let mut bands = bands.iter().map(|rows| {
        band_features(
            task,
            size,
            rows,
            most / bands.len(),
            every,
            spectrum,
            scratch,
        )
    });
    let mut all = bands.next().expect("at least one band");
    for band in bands {
        for (all, band) in all.iter_mut().zip(band) {
            let blocks = all.source.len();
            all.source.extend(band.source);
            all.encode.extend(band.encode);
            all.luma.extend(band.luma);
            if let Some((all, band)) = all.unrepeated.as_mut().zip(band.unrepeated) {
                all.source.extend(band.source);
                all.encode.extend(band.encode);
            }
            all.windows.extend(band.windows.into_iter().map(|w| Window {
                block: w.block + blocks,
                ..w
            }));
        }
    }
    all
}

fn band_features(
    task: &Task,
    size: &Size,
    rows: &Range<usize>,
    most: usize,
    every: [usize; 2],
    spectrum: &Spectrum,
    scratch: &mut Vec<Complex<f32>>,
) -> FrameFeatures {
    let (w, h) = (size.width, rows.len());
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let luma_unit = 1.0 / (1u32 << fraction(10)) as f32;
    let unit = 1.0 / (1u32 << (2 * fraction(size.depth))) as f32;
    let whole = |mut values: Vec<f32>| {
        values.iter_mut().for_each(|v| *v *= unit);
        values
    };
    let source_luma = task.source.plane(size, 0, rows);
    let encode_luma = task.encode.plane(size, 0, rows);
    let small = halve(&encode_luma, w, h);
    let small_source = halve(&source_luma, w, h);
    let lost = fine(&apart(&small_source, &small), cw, ch);
    let fine_luma = fine(&source_luma, w, h);
    let mut luma_before = None;
    let around = rows.start.saturating_sub(AROUND)..(rows.end + AROUND).min(size.height);
    let above = rows.start - around.start;
    let motion = task.before.as_ref().map(|before| {
        let plane = before.0.plane(size, 0, &around);
        let texture = fine(&plane, w, around.len());
        let soft_before = apart(&plane, &texture);
        luma_before = Some(texture);
        Motion::find(apart(&source_luma, &fine_luma), soft_before, w, h, above)
    });
    let mut luma_planes = Some((source_luma, fine_luma, encode_luma));
    let bars = has_bars(&task.source, size);

    std::array::from_fn(|p| {
        let (width, height) = if p == 0 { (w, h) } else { (cw, ch) };
        let (source, fine_source, encode) = luma_planes.take().unwrap_or_else(|| {
            let source = task.source.plane(size, p, rows);
            let texture = fine(&source, width, height);
            (source, texture, task.encode.plane(size, p, rows))
        });
        let fine_encode = fine(&encode, width, height);
        let mut luma = mean(if p == 0 { &encode } else { &small }, width);
        for l in &mut luma.values {
            *l *= luma_unit;
        }
        let shared = (p > 0).then(|| {
            let own = apart(&fine_source, &fine_encode);
            [
                whole(covariance(&own, &lost, width)),
                whole(texture_variance(&own, width).values),
                whole(texture_variance(&lost, width).values),
            ]
        });
        let source_texture = texture_variance(&fine_source, width);
        let unrepeated = task
            .before
            .as_ref()
            .zip(motion.as_ref())
            .map(|(before, motion)| {
                let height = if p == 0 {
                    around.len()
                } else {
                    around.len().div_ceil(2)
                };
                let texture = |plane: &[i16]| fine(plane, width, height);
                let fine_before = luma_before
                    .take()
                    .unwrap_or_else(|| texture(&before.0.plane(size, p, &around)));
                let encode_before = texture(&before.1.plane(size, p, &around));
                let Unrepeated { source, encode } = motion.unrepeated(
                    [&fine_source, &fine_encode],
                    [&fine_before, &encode_before],
                    &source_texture,
                    width,
                    p > 0,
                    every[usize::from(p > 0)],
                    spectrum,
                    scratch,
                );
                Unrepeated {
                    source: whole(source),
                    encode: whole(encode),
                }
            });
        Features {
            encode: whole(texture_variance(&fine_encode, width).values),
            columns: source_texture.columns,
            windows: windows(
                [&source, &encode],
                width,
                &source_texture,
                shared.as_ref(),
                most,
                unit,
                spectrum,
                scratch,
            ),
            source: whole(source_texture.values),
            luma: luma.values,
            unrepeated,
            shown_again: false,
            bars,
        }
    })
}

/// Band energies of windows side by side, averaged with their neighbors.
fn windows(
    [source, encode]: [&[i16]; 2],
    width: usize,
    blocks: &Blocks,
    shared: Option<&[Vec<f32>; 3]>,
    most: usize,
    unit: f32,
    spectrum: &Spectrum,
    scratch: &mut Vec<Complex<f32>>,
) -> Vec<Window> {
    let (columns, rows) = (blocks.columns.div_ceil(2), blocks.rows.div_ceil(2));
    // Every window needs its neighbors, so large pictures are thinned out in groups of rows.
    let keep = (columns * rows).div_ceil(most).max(1);
    let wanted = |row: usize| (row / 2).is_multiple_of(keep);
    let mut bands: Vec<Option<[[f32; BANDS]; 2]>> = vec![None; columns * rows];
    for row in 0..rows {
        let near = row.saturating_sub(1)..(row + 2).min(rows);
        if !near.into_iter().any(wanted) {
            continue;
        }
        for column in 0..columns {
            let start = row * BLOCK * width + column * BLOCK;
            bands[row * columns + column] =
                Some(spectrum.pair([&source[start..], &encode[start..]], width, scratch));
        }
    }
    let mut out = Vec::new();
    for row in (0..rows).filter(|&r| wanted(r)) {
        for column in 0..columns {
            let mut sums = [[0f32; BANDS]; 2];
            for dy in -1..=1isize {
                for dx in -1..=1isize {
                    let y = row.saturating_add_signed(dy).min(rows - 1);
                    let x = column.saturating_add_signed(dx).min(columns - 1);
                    if let Some(near) = &bands[y * columns + x] {
                        for (sum, near) in sums.iter_mut().flatten().zip(near.iter().flatten()) {
                            *sum += near * unit / 9.0;
                        }
                    }
                }
            }
            let block = 2 * row * blocks.columns + 2 * column;
            out.push(Window {
                block,
                source: sums[0],
                encode: sums[1],
                shared: shared.map_or([0.0; 3], |s| std::array::from_fn(|i| s[i][block])),
            });
        }
    }
    out
}

/// Steps the search for motion goes to either side.
const SIDE: i32 = 12;

simd! {
fn add_squares(sums: &mut [f32], a: &[i16], b: &[i16]) {
    for ((sum, a), b) in sums.iter_mut().zip(a).zip(b) {
        let d = i32::from(*a) - i32::from(*b);
        *sum += (d * d) as f32;
    }
}
}

/// Where each block was in the frame before, in luma pixels.
struct Motion {
    vectors: Vec<(i32, i32)>,
    columns: usize,
    rows: usize,
    /// Pixels a step of the search spans.
    step: i32,
    /// Rows the frame before has above the first row of this one.
    above: usize,
}

impl Motion {
    /// Expects both frames without their fine texture.
    fn find(now: Vec<i16>, before: Vec<i16>, width: usize, height: usize, above: usize) -> Self {
        let shrink = |mut plane: Vec<i16>| {
            let mut w = width;
            let mut h = plane.len() / w;
            let mut step = 1;
            while step == 1 || w > 1100 {
                plane = halve(&plane, w, h);
                (w, h) = (w.div_ceil(2), h.div_ceil(2));
                step *= 2;
            }
            (plane, w, h, step)
        };
        let ((now, w, h, step), (before, _, h_before, _)) = (shrink(now), shrink(before));
        let cell = STEP / step;
        let (columns, rows) = (width / STEP - 1, height / STEP - 1);
        let mut best = vec![(f32::MAX, (0, 0)); columns * rows];
        let mut order: Vec<(i32, i32)> = (-6..=6)
            .flat_map(|y| (-SIDE..=SIDE).map(move |x| (y, x)))
            .collect();
        order.sort_by_key(|(y, x)| y * y + x * x);
        let side = SIDE as usize;
        let mut padded = Vec::with_capacity(h_before * (w + 2 * side));
        for line in before.chunks_exact(w) {
            padded.extend(std::iter::repeat_n(line[0], side));
            padded.extend_from_slice(line);
            padded.extend(std::iter::repeat_n(line[w - 1], side));
        }
        let mut line = vec![0f32; w];
        let mut sums = vec![0f32; (columns + 1) * (rows + 1)];
        for (dy, dx) in order {
            for (row, sums) in sums.chunks_exact_mut(columns + 1).enumerate() {
                line.fill(0.0);
                for y in row * cell..((row + 1) * cell).min(h) {
                    let from = ((y + above / step) as i32 - dy).clamp(0, h_before as i32 - 1)
                        as usize
                        * (w + 2 * side);
                    add_squares(
                        &mut line,
                        &now[y * w..],
                        &padded[(from as i32 + SIDE - dx) as usize..],
                    );
                }
                for (sum, part) in sums.iter_mut().zip(line.chunks(cell)) {
                    *sum = part.iter().sum();
                }
            }
            for (i, best) in best.iter_mut().enumerate() {
                let at = i / columns * (columns + 1) + i % columns;
                let cost =
                    sums[at] + sums[at + 1] + sums[at + columns + 1] + sums[at + columns + 2];
                if cost < best.0 {
                    *best = (cost, (dy, dx));
                }
            }
        }
        Motion {
            vectors: best.into_iter().map(|b| b.1).collect(),
            columns,
            rows,
            step: step as i32,
            above,
        }
    }

    /// Half the texture variance left once the frame before is moved into place.
    fn unrepeated(
        &self,
        [now, encode]: [&[i16]; 2],
        [before, encode_before]: [&[i16]; 2],
        blocks: &Blocks,
        width: usize,
        chroma: bool,
        every: usize,
        spectrum: &Spectrum,
        scratch: &mut Vec<Complex<f32>>,
    ) -> Unrepeated {
        let above = if chroma { self.above / 2 } else { self.above };
        let difference = |block: usize, by: (i32, i32)| {
            let corner = (block / blocks.columns * STEP, block % blocks.columns * STEP);
            variance_apart(now, before, width, above, corner, by) / 2.0
        };
        let (source, encode) = (0..blocks.values.len())
            .map(|block| {
                let (row, column) = (block / blocks.columns, block % blocks.columns);
                if !(row + column).is_multiple_of(every) {
                    return (f32::NAN, f32::NAN);
                }
                let (mut at, mut reach) = if chroma {
                    let near = (2 * row + 1).min(self.rows - 1) * self.columns
                        + (2 * column + 1).min(self.columns - 1);
                    let v = self.vectors[near];
                    ((v.0 * self.step / 2, v.1 * self.step / 2), self.step / 4)
                } else {
                    let v = self.vectors[row * self.columns + column];
                    ((v.0 * self.step, v.1 * self.step), self.step / 2)
                };
                let mut best = difference(block, at);
                while reach > 0 {
                    let center = at;
                    for (dy, dx) in [(reach, 0), (-reach, 0), (0, reach), (0, -reach)] {
                        let near = (center.0 + dy, center.1 + dx);
                        let left = difference(block, near);
                        if left < best {
                            (best, at) = (left, near);
                        }
                    }
                    reach /= 2;
                }
                let corner = (row * STEP, column * STEP);
                let texture = |values, above| Texture {
                    values,
                    width,
                    above,
                };
                between_pixels(
                    [now, encode].map(|t| texture(t, 0)),
                    [before, encode_before].map(|t| texture(t, above)),
                    corner,
                    at,
                    spectrum,
                    scratch,
                )
                .filter(|between| between.0 < best)
                .unwrap_or_else(|| {
                    let encode = variance_apart(encode, encode_before, width, above, corner, at);
                    (best, encode / 2.0)
                })
            })
            .unzip();
        Unrepeated { source, encode }
    }
}

simd! {
/// Variance of the difference between a block and the one `by` pixels away in the frame before, which has more rows `above`.
fn variance_apart(
    now: &[i16],
    before: &[i16],
    width: usize,
    above: usize,
    corner: (usize, usize),
    by: (i32, i32),
) -> f32 {
    let (top, left) = corner;
    let start = left as i32 - by.1;
    let inside = start >= 0 && start as usize + BLOCK <= width;
    let last = (before.len() / width) as i32 - 1;
    let (mut sum, mut squares) = (0i32, [0f32; 8]);
    for y in top..top + BLOCK {
        let from = ((y + above) as i32 - by.0).clamp(0, last) as usize * width;
        let line = &now[y * width + left..][..BLOCK];
        let mut edge = [0i16; BLOCK];
        let other = if inside {
            &before[from + start as usize..][..BLOCK]
        } else {
            for (x, e) in edge.iter_mut().enumerate() {
                *e = before[from + (start + x as i32).clamp(0, width as i32 - 1) as usize];
            }
            &edge
        };
        let (line, other) = (line.as_chunks::<16>().0, other.as_chunks::<16>().0);
        for (a, b) in line.iter().zip(other) {
            let mut d = [0i16; 16];
            for i in 0..16 {
                d[i] = a[i].wrapping_sub(b[i]);
            }
            let mut two = [0i32; 8];
            for i in 0..8 {
                two[i] = i32::from(d[2 * i]) * i32::from(d[2 * i]) + i32::from(d[2 * i + 1]) * i32::from(d[2 * i + 1]);
            }
            for i in 0..8 {
                squares[i] += two[i] as f32;
            }
            for d in d {
                sum += i32::from(d);
            }
        }
    }
    let n = (BLOCK * BLOCK) as f32;
    let mean = sum as f32 / n;
    squares.iter().sum::<f32>() / n - mean * mean
}
}

#[cfg(test)]
pub fn measure_pictures(
    sources: Vec<Picture>,
    encodes: Vec<Picture>,
    size: Size,
) -> Vec<FrameFeatures> {
    let frames = sources.len();
    let mut lineup = Lineup::new(size, frames);
    let mut features: Vec<_> = sources
        .into_iter()
        .zip(encodes)
        .map(|(source, encode)| {
            let task = lineup.next(source, encode);
            frame_features(&task, &size, frames, &Spectrum::new(), &mut Vec::new())
        })
        .collect();
    lineup.mark(&mut features);
    features
}
