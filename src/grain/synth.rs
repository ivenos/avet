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
    /// The part a decoder takes its blocks from.
    fn taken(&self) -> impl Iterator<Item = &[i32]> {
        let margin = if self.chroma { 6 } else { 9 };
        self.grain
            .chunks_exact(self.width)
            .skip(margin)
            .map(move |line| &line[margin..self.width - margin])
    }

    fn power(&self) -> f32 {
        let (mut sum, mut count) = (0f32, 0);
        for line in self.taken() {
            sum += line.iter().map(|&g| (g * g) as f32).sum::<f32>();
            count += line.len();
        }
        sum / count as f32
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

/// Bits below the whole value in a piece of picture. Grain has less range than samples.
const FRACTION: u32 = 4;

simd! {
fn round(to: &mut [i16], from: &[f32]) {
    for (to, from) in to.iter_mut().zip(from) {
        // SAFETY: a decoder keeps grain within 2048, so the product fits.
        *to = unsafe { (from * (1u32 << FRACTION) as f32).round_ties_even().to_int_unchecked::<i32>() } as i16;
    }
}
}

/// A piece of picture laid out of the template the way a decoder does it, overlap included.
pub fn lay_out(
    template: &Template,
    size: usize,
    offsets: &mut impl FnMut() -> (usize, usize),
) -> Vec<i16> {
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
    let mut whole = vec![0i16; size * size];
    for (to, from) in whole.chunks_exact_mut(size).zip(lines) {
        round(to, &from[..size]);
    }
    whole
}

fn tile_offsets(seed: u16) -> impl FnMut() -> (usize, usize) {
    let mut random = Random(seed | 1);
    move || {
        let bits = random.bits(8);
        (bits & 15, bits >> 4)
    }
}

fn even_offsets() -> impl FnMut() -> (usize, usize) {
    const EACH_WAY: usize = 5;
    let mut tile = 0;
    move || {
        let (row, column) = (tile / EACH_WAY % EACH_WAY, tile % EACH_WAY);
        tile += 1;
        let far = |i: usize| (2 * i) % EACH_WAY * 15 / (EACH_WAY - 1);
        (far(row + column), far(column + 2 * row))
    }
}

/// Band energies and texture variance of one template laid out over a picture.
pub fn sample(
    spectrum: &Spectrum,
    template: &Template,
    scratch: &mut Vec<Complex<f32>>,
) -> ([f32; BANDS], f32) {
    const SIZE: usize = 160;
    let picture = lay_out(template, SIZE, &mut even_offsets());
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

/// Texture variance that a template leaves in a picture of whole numbers, by what it is multiplied with.
pub struct Rounded {
    by: Vec<f32>,
    texture: Vec<f32>,
}

impl Rounded {
    pub fn new(template: &Template) -> Self {
        const SIZE: usize = 160;
        let picture = lay_out(template, SIZE, &mut even_offsets());
        let deviation = template.power().sqrt().max(1.0);
        let by: Vec<f32> = (0..14).map(|i| 0.1 * 1.27f32.powi(i) / deviation).collect();
        let mut rounded = vec![0; picture.len()];
        let texture = by
            .iter()
            .map(|&by| {
                round_scaled(&mut rounded, &picture, by / f32::from(1i16 << FRACTION));
                mean_texture(&rounded, SIZE)
            })
            .collect();
        Rounded { by, texture }
    }

    pub fn factor(&self, texture: f32) -> Option<f32> {
        let i = self.texture.iter().position(|&t| t >= texture)?;
        let before = i.checked_sub(1)?;
        let share = (texture - self.texture[before]) / (self.texture[i] - self.texture[before]);
        Some(self.by[before] + share * (self.by[i] - self.by[before]))
    }
}

simd! {
fn round_scaled(out: &mut [i16], values: &[i16], by: f32) {
    for (out, &v) in out.iter_mut().zip(values) {
        *out = ((f32::from(v) * by).round_ties_even() as i16) << FRACTION;
    }
}
}

fn mean_texture(picture: &[i16], size: usize) -> f32 {
    let blocks = texture_variance(&fine(picture, size, size), size);
    blocks.values.iter().sum::<f32>() / (blocks.values.len() << (2 * FRACTION)) as f32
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

/// Draws a look is measured on, and one that others are worked out from.
pub const DRAWS: usize = 8;
pub const MANY_DRAWS: usize = 64;

/// Noise of the draws every look is measured on.
static NOISE: LazyLock<[[Vec<i32>; MANY_DRAWS]; 3]> = LazyLock::new(|| {
    std::array::from_fn(|plane| std::array::from_fn(|draw| noise(draw_seed(draw), plane)))
});

fn draw_seed(draw: usize) -> u16 {
    7391u16.wrapping_add(8111u16.wrapping_mul(draw as u16))
}

pub fn look(
    spectrum: &Spectrum,
    filter: &Filter,
    plane: usize,
    luma: Option<&[Template]>,
    depth: u8,
    draws: usize,
    scratch: &mut Vec<Complex<f32>>,
) -> Look {
    const SIZE: usize = 96;
    let mut pattern = [0f32; BANDS];
    let mut texture = 0.0;
    let mut power = 0.0;
    let mut correlation = [0f32; 3];
    let starts: Vec<usize> = (0..25).map(|i| i / 5 * 16 * SIZE + i % 5 * 16).collect();
    for draw in 0..draws {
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
        deviation: (power / draws as f32).sqrt(),
        texture: texture / power.max(1e-6),
        luma_correlation: correlation[0] / (correlation[1] * correlation[2]).sqrt().max(1e-20),
    }
}

/// The templates `look` measures, for the chroma planes above them.
pub fn luma_draws(filter: &Filter, depth: u8, draws: usize) -> Vec<Template> {
    let noise = NOISE[0][..draws].iter();
    noise
        .map(|noise| shape(filter, noise, 0, None, depth))
        .collect()
}
