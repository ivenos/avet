use super::gaussian::GAUSSIAN;
use super::picture::{STEP, fine, texture_variance};
use super::simd::simd;
use super::spectrum::{BANDS, BLOCK, Spectrum};
use rustfft::num_complex::Complex;
use std::sync::LazyLock;

pub const TAPS: usize = 24;
const LUMA: (usize, usize) = (82, 73);
const CHROMA: (usize, usize) = (44, 38);

/// The random numbers a decoder draws, AV1 specification 7.18.3.2.
struct Random(u16);

impl Random {
    fn bits(&mut self, bits: u32) -> usize {
        let r = self.0;
        let bit = (r ^ (r >> 1) ^ (r >> 3) ^ (r >> 12)) & 1;
        self.0 = (r >> 1) | (bit << 15);
        usize::from((self.0 >> (16 - bits)) & ((1 << bits) - 1))
    }
}

/// Autoregressive filter of one plane. `luma` is the share of the luma grain in a chroma plane.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Filter {
    pub taps: [i8; TAPS],
    pub luma: i8,
    pub shift: u8,
    /// Halvings of the noise before the filter, so that its output stays clear of the decoder's limits.
    pub scale: u8,
}

pub struct Template {
    pub grain: Vec<i32>,
    pub width: usize,
    chroma: bool,
}

impl Template {
    /// Mean square of the part a decoder takes its blocks from.
    fn power(&self) -> f32 {
        let margin = if self.chroma { 6 } else { 9 };
        let height = self.grain.len() / self.width;
        let mut sum = 0f32;
        for y in margin..height {
            for &g in &self.grain[y * self.width + margin..(y + 1) * self.width - margin] {
                sum += (g * g) as f32;
            }
        }
        sum / ((height - margin) * (self.width - 2 * margin)) as f32
    }
}

fn round2(value: i32, shift: u32) -> i32 {
    if shift == 0 {
        value
    } else {
        (value + (1 << (shift - 1))) >> shift
    }
}

fn noise(seed: u16, plane: usize) -> Vec<i32> {
    let (width, height) = if plane == 0 { LUMA } else { CHROMA };
    let mut random = Random(seed ^ [0, 0xb524, 0x49d8][plane]);
    (0..width * height)
        .map(|_| i32::from(GAUSSIAN[random.bits(11)]))
        .collect()
}

/// The grain a decoder builds from a frame's seed, AV1 specification 7.18.3.3, for lag 3.
/// `plane` is 0 for luma; chroma planes of 4:2:0 also take the luma template.
pub fn template(
    filter: &Filter,
    seed: u16,
    plane: usize,
    luma: Option<&Template>,
    depth: u8,
) -> Template {
    shape(filter, &noise(seed, plane), plane, luma, depth)
}

simd! {
fn shape(filter: &Filter, noise: &[i32], plane: usize, luma: Option<&Template>, depth: u8) -> Template {
    let (width, height) = if plane == 0 { LUMA } else { CHROMA };
    let less = u32::from(12 - depth + filter.scale);
    let mut grain: Vec<i32> = noise.iter().map(|&n| round2(n, less)).collect();
    let half = 128 << (depth - 8);
    let shift = u32::from(filter.shift);
    let taps = filter.taps.map(i32::from);
    let columns = width - 6;
    let mut sums = vec![0i32; columns];
    for y in 3..height {
        sums.fill(0);
        for (i, &tap) in taps[..21].iter().enumerate().filter(|(_, t)| **t != 0) {
            let start = (y - 3 + i / 7) * width + i % 7;
            for (sum, &value) in sums.iter_mut().zip(&grain[start..start + columns]) {
                *sum += tap * value;
            }
        }
        if let Some(luma) = luma.filter(|_| filter.luma != 0) {
            for (x, sum) in sums.iter_mut().enumerate() {
                let at = (2 * (y - 3) + 3) * luma.width + 2 * x + 3;
                let four = luma.grain[at]
                    + luma.grain[at + 1]
                    + luma.grain[at + luma.width]
                    + luma.grain[at + luma.width + 1];
                *sum += i32::from(filter.luma) * round2(four, 2);
            }
        }
        for x in 0..columns {
            let at = y * width + x + 3;
            let left = taps[21] * grain[at - 3] + taps[22] * grain[at - 2] + taps[23] * grain[at - 1];
            grain[at] = (grain[at] + round2(sums[x] + left, shift)).clamp(-half, half - 1);
        }
    }
    Template { grain, width, chroma: plane > 0 }
}
}

/// A piece of picture laid out of the template the way a decoder does it, overlap included.
pub fn lay_out(
    template: &Template,
    size: usize,
    offsets: &mut impl FnMut() -> (usize, usize),
) -> Vec<f32> {
    let (tile, margin, step) = if template.chroma {
        (16, 6, 1)
    } else {
        (32, 9, 2)
    };
    let blend: &[(f32, f32)] = if template.chroma {
        &[(23.0 / 32.0, 22.0 / 32.0)]
    } else {
        &[(27.0 / 32.0, 17.0 / 32.0), (17.0 / 32.0, 27.0 / 32.0)]
    };
    let reach = tile + blend.len();
    let full = size + reach;
    let mut out = vec![0f32; full * full];
    let mut strip = vec![0f32; reach * full];
    for top in (0..size).step_by(tile) {
        for left in (0..size).step_by(tile) {
            let (oy, ox) = offsets();
            let seam = if left > 0 { blend } else { &[] };
            for y in 0..reach {
                let from = (margin + oy * step + y) * template.width + margin + ox * step;
                let new = &template.grain[from..from + reach];
                let old = &mut strip[y * full + left..][..reach];
                for ((old, &new), (keep, take)) in old.iter_mut().zip(new).zip(seam) {
                    *old = *old * keep + new as f32 * take;
                }
                for (old, &new) in old.iter_mut().zip(new).skip(seam.len()) {
                    *old = new as f32;
                }
            }
        }
        for (y, new) in strip.chunks_exact(full).enumerate() {
            let old = &mut out[(top + y) * full..][..full];
            match blend.get(y) {
                Some((keep, take)) if top > 0 => {
                    for (old, new) in old.iter_mut().zip(new) {
                        *old = *old * keep + new * take;
                    }
                }
                _ => old.copy_from_slice(new),
            }
        }
    }
    let lines = out.chunks_exact(full).take(size);
    lines.flat_map(|line| &line[..size]).copied().collect()
}

fn tile_offsets(seed: u16) -> impl FnMut() -> (usize, usize) {
    let mut random = Random(seed | 1);
    move || {
        let bits = random.bits(8);
        (bits & 15, bits >> 4)
    }
}

/// Band energies and texture variance of one template laid out over a picture.
pub fn sample(
    spectrum: &Spectrum,
    template: &Template,
    seed: u16,
    scratch: &mut Vec<Complex<f32>>,
) -> ([f32; BANDS], f32) {
    const SIZE: usize = 160;
    let picture = lay_out(template, SIZE, &mut tile_offsets(seed.rotate_left(5)));
    let mut pattern = [0f32; BANDS];
    let starts: Vec<usize> = (0..24)
        .map(|i| i / 5 * BLOCK * SIZE + i % 5 * BLOCK)
        .chain((0..16).map(|i| (i / 4 * SIZE + i % 4) * BLOCK + STEP * (SIZE + 1)))
        .collect();
    for pair in starts.chunks_exact(2) {
        for bands in spectrum.pair([&picture[pair[0]..], &picture[pair[1]..]], SIZE, scratch) {
            for (sum, b) in pattern.iter_mut().zip(bands) {
                *sum += b;
            }
        }
    }
    (pattern, mean_texture(&picture, SIZE))
}

fn mean_texture(picture: &[f32], size: usize) -> f32 {
    let blocks = texture_variance(&fine(picture, size, size), size, size);
    blocks.values.iter().sum::<f32>() / blocks.values.len() as f32
}

/// What a filter's grain looks like on average.
#[derive(Clone)]
pub struct Look {
    /// Band energies, normalized to unit energy.
    pub pattern: [f32; BANDS],
    /// Deviation of the template a decoder scales.
    pub deviation: f32,
    /// Texture variance once the template is scaled to a deviation of one.
    pub texture: f32,
    /// Correlation with the luma grain below it.
    pub luma_correlation: f32,
}

pub const DRAWS: usize = 8;

/// Noise of the draws every look is measured on.
static NOISE: LazyLock<[[Vec<i32>; DRAWS]; 3]> = LazyLock::new(|| {
    std::array::from_fn(|plane| std::array::from_fn(|draw| noise(draw_seed(draw), plane)))
});

fn draw_seed(draw: usize) -> u16 {
    7391 + 8111 * draw as u16
}

pub fn look(
    spectrum: &Spectrum,
    filter: &Filter,
    plane: usize,
    luma: Option<&[Template]>,
    depth: u8,
    scratch: &mut Vec<Complex<f32>>,
) -> Look {
    const SIZE: usize = 96;
    let mut pattern = [0f32; BANDS];
    let mut texture = 0.0;
    let mut power = 0.0;
    let mut correlation = [0f32; 3];
    let starts: Vec<usize> = (0..25).map(|i| i / 5 * 16 * SIZE + i % 5 * 16).collect();
    for draw in 0..DRAWS {
        let below = luma.map(|l| &l[draw]);
        let drawn = shape(filter, &NOISE[plane][draw], plane, below, depth);
        if let Some(below) = below {
            for y in 6..CHROMA.1 - 1 {
                for x in 6..CHROMA.0 - 7 {
                    let at = (2 * (y - 3) + 3) * below.width + 2 * (x - 3) + 3;
                    let four = below.grain[at]
                        + below.grain[at + 1]
                        + below.grain[at + below.width]
                        + below.grain[at + below.width + 1];
                    let (a, b) = (four as f32 / 4.0, drawn.grain[y * drawn.width + x] as f32);
                    correlation[0] += a * b;
                    correlation[1] += a * a;
                    correlation[2] += b * b;
                }
            }
        }
        power += drawn.power();
        let picture = lay_out(&drawn, SIZE, &mut tile_offsets(draw_seed(draw)));
        texture += mean_texture(&picture, SIZE);
        for pair in starts.chunks(2) {
            let second = *pair.last().unwrap_or(&pair[0]);
            let [a, b] = spectrum.pair([&picture[pair[0]..], &picture[second..]], SIZE, scratch);
            for band in 0..BANDS {
                pattern[band] += a[band] + if pair.len() == 2 { b[band] } else { 0.0 };
            }
        }
    }
    spectrum.normalize(&mut pattern);
    Look {
        pattern,
        deviation: (power / DRAWS as f32).sqrt(),
        texture: texture / power.max(1e-6),
        luma_correlation: correlation[0] / (correlation[1] * correlation[2]).sqrt().max(1e-20),
    }
}

/// The templates `look` measures, for the chroma planes above them.
pub fn luma_draws(filter: &Filter, depth: u8) -> Vec<Template> {
    let noise = NOISE[0].iter();
    noise
        .map(|noise| shape(filter, noise, 0, None, depth))
        .collect()
}
