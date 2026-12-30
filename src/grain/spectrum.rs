use super::simd::simd;
use rustfft::{Fft, FftPlanner, num_complex::Complex};
use std::f32::consts::PI;
use std::sync::Arc;

pub const BLOCK: usize = 32;
pub const BANDS: usize = 26;
const RINGS: usize = 8;
const HALF: usize = BLOCK / 2 + 1;
const RING_EDGES: [f32; RINGS + 1] = [0.03, 0.075, 0.12, 0.175, 0.24, 0.31, 0.39, 0.5, 0.72];

/// Splits a block's texture into grain sizes and directions.
pub struct Spectrum {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Every frequency in use: its place and that of its mirror, band and share.
    bins: Vec<(usize, usize, usize, f32)>,
    /// Same weight for each ring, whatever its number of directions.
    pub weights: [f32; BANDS],
    ring_radius: [f32; RINGS],
    first_band: [usize; RINGS],
    cosine: [f64; BLOCK],
    /// Place of every frequency's mirror and how fine it is: 1 and 2 are those below the finest, 3.
    fineness: Vec<(usize, usize)>,
}

fn directions(ring: usize) -> usize {
    if (1..=6).contains(&ring) { 4 } else { 1 }
}

fn frequency(index: usize) -> f32 {
    if index < BLOCK / 2 {
        index as f32 / BLOCK as f32
    } else {
        index as f32 / BLOCK as f32 - 1.0
    }
}

fn angle_apart(angle: f32, direction: usize) -> f32 {
    let d = (angle - direction as f32 * PI / 4.0).rem_euclid(PI);
    d.min(PI - d)
}

fn mirrored(column: usize) -> f32 {
    if column == 0 || column == BLOCK / 2 {
        1.0
    } else {
        2.0
    }
}

/// How far a pattern is off once the strength is set.
pub fn misses(pattern: &[f32; BANDS], wanted: &[f32; BANDS], weights: &[f32; BANDS]) -> f32 {
    let off: [f32; BANDS] =
        std::array::from_fn(|b| (pattern[b].max(1e-9) / wanted[b].max(1e-6)).ln());
    let total = weights.iter().sum::<f32>().max(1e-9);
    let mean = off.iter().zip(weights).map(|(d, w)| d * w).sum::<f32>() / total;
    off.iter()
        .zip(weights)
        .map(|(d, w)| w * ((d - mean).powi(2) + 0.003).sqrt())
        .sum::<f32>()
        / total
}

simd! {
/// Two blocks as real and imaginary part, without their means and faded out to the edges.
fn gather(values: &mut [Complex<f32>], blocks: [&[i16]; 2], width: usize, window: &[f32]) {
    let [a, b] = blocks;
    let lines = || a.chunks(width).zip(b.chunks(width)).take(BLOCK).map(|(a, b)| (&a.as_chunks::<8>().0[..BLOCK / 8], &b.as_chunks::<8>().0[..BLOCK / 8]));
    let mut sums = [[0i32; 8]; 2];
    for (a, b) in lines() {
        for (a, b) in a.iter().zip(b) {
            for i in 0..8 {
                sums[0][i] += i32::from(a[i]);
                sums[1][i] += i32::from(b[i]);
            }
        }
    }
    let mean = sums.map(|s| s.iter().sum::<i32>() as f32 / (BLOCK * BLOCK) as f32);
    for (((a, b), values), window) in lines().zip(values.chunks_exact_mut(BLOCK)).zip(window.chunks_exact(BLOCK)) {
        for (((v, a), b), w) in values.iter_mut().zip(a.as_flattened()).zip(b.as_flattened()).zip(window) {
            *v = Complex::new((f32::from(*a) - mean[0]) * w, (f32::from(*b) - mean[1]) * w);
        }
    }
}
}

simd! {
fn turn(from: &[Complex<f32>], to: &mut [Complex<f32>]) {
    const SIDE: usize = 4;
    for top in (0..BLOCK).step_by(SIDE) {
        for left in (0..BLOCK).step_by(SIDE) {
            for y in top..top + SIDE {
                for x in left..left + SIDE {
                    to[x * BLOCK + y] = from[y * BLOCK + x];
                }
            }
        }
    }
}
}

impl Spectrum {
    pub fn new() -> Self {
        let hann: Vec<f32> = (0..BLOCK)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * (i + 1) as f32 / (BLOCK + 1) as f32).cos())
            .collect();
        let window: Vec<f32> = (0..BLOCK * BLOCK)
            .map(|i| hann[i / BLOCK] * hann[i % BLOCK])
            .collect();
        let energy: f32 = window.iter().map(|w| w * w).sum();

        let mut first_band = [0; RINGS];
        for ring in 1..RINGS {
            first_band[ring] = first_band[ring - 1] + directions(ring - 1);
        }
        let mut bins = Vec::new();
        let mut totals = [0f32; BANDS];
        let mut radius = [(0f32, 0f32); RINGS];
        for row in 0..BLOCK {
            for column in 0..HALF {
                let (fy, fx) = (frequency(row), column as f32 / BLOCK as f32);
                let r = fy.hypot(fx);
                let Some(ring) = (0..RINGS).find(|&i| r >= RING_EDGES[i] && r < RING_EDGES[i + 1])
                else {
                    continue;
                };
                let share = mirrored(column);
                radius[ring].0 += r * share;
                radius[ring].1 += share;
                let angle = fy.atan2(fx);
                let direction = (0..directions(ring))
                    .min_by(|&a, &b| angle_apart(angle, a).total_cmp(&angle_apart(angle, b)))
                    .unwrap_or(0);
                let band = first_band[ring] + direction;
                totals[band] += share;
                let mirror = (BLOCK - column) % BLOCK * BLOCK + (BLOCK - row) % BLOCK;
                bins.push((column * BLOCK + row, mirror, band, share));
            }
        }
        for bin in &mut bins {
            bin.3 /= 4.0 * totals[bin.2] * energy;
        }
        let mut weights = [0f32; BANDS];
        for ring in 0..RINGS {
            for d in 0..directions(ring) {
                weights[first_band[ring] + d] = 1.0 / (RINGS * directions(ring)) as f32;
            }
        }
        let fineness = (0..BLOCK * BLOCK)
            .map(|at| {
                let (row, column) = (at / BLOCK, at % BLOCK);
                let mirror = (BLOCK - row) % BLOCK * BLOCK + (BLOCK - column) % BLOCK;
                let waves = row.min(BLOCK - row).max(column.min(BLOCK - column));
                (mirror, (waves / 3).saturating_sub(1).min(3))
            })
            .collect();
        Spectrum {
            fineness,
            fft: FftPlanner::new().plan_fft_forward(BLOCK),
            window,
            bins,
            weights,
            ring_radius: radius.map(|(sum, n)| sum / n),
            first_band,
            cosine: std::array::from_fn(|i| {
                (std::f64::consts::TAU * i as f64 / BLOCK as f64).cos()
            }),
        }
    }

    /// Share of the energy of two blocks that isn't detail finer than the pixels, which doesn't move with the picture and shows in the finest frequencies.
    pub fn without_aliasing(
        &self,
        [a, b]: [&[f32]; 2],
        scratch: &mut Vec<Complex<f32>>,
    ) -> [f32; 2] {
        /// How the energy falls off, from the frequencies of 6 to 8 waves a block over 9 to 11 to the rest.
        const FALL: f32 = 1.5;
        const N: usize = BLOCK * BLOCK;
        scratch.resize(
            2 * N + self.fft.get_inplace_scratch_len(),
            Complex::default(),
        );
        let (values, rest) = scratch.split_at_mut(N);
        let (turned, work) = rest.split_at_mut(N);
        for (((v, a), b), w) in values.iter_mut().zip(a).zip(b).zip(&self.window) {
            *v = Complex::new(a * w, b * w);
        }
        self.fft.process_with_scratch(values, work);
        turn(values, turned);
        self.fft.process_with_scratch(turned, work);
        let mut sums = [[0f32; 2]; 4];
        let mut counts = [0f32; 4];
        for (p, &(mirror, fineness)) in turned.iter().zip(&self.fineness) {
            let q = turned[mirror].conj();
            sums[fineness][0] += (p + q).norm_sqr();
            sums[fineness][1] += (p - q).norm_sqr();
            counts[fineness] += 1.0;
        }
        [0, 1].map(|i| {
            let [coarse, lower, next, finest] = sums.map(|s| s[i]);
            let (lower_each, next_each) = (lower / counts[1], next / counts[2]);
            let fall = (next_each / lower_each.max(1e-9)).min(1.0).powf(FALL);
            let below = coarse + lower + next;
            (below + finest.min(next_each * fall * counts[3])) / (below + finest).max(1e-9)
        })
    }

    /// Band energies of two blocks at once; white noise of variance v gives v in every band.
    pub fn pair(
        &self,
        blocks: [&[i16]; 2],
        width: usize,
        scratch: &mut Vec<Complex<f32>>,
    ) -> [[f32; BANDS]; 2] {
        const N: usize = BLOCK * BLOCK;
        scratch.resize(
            2 * N + self.fft.get_inplace_scratch_len(),
            Complex::default(),
        );
        let (values, rest) = scratch.split_at_mut(N);
        let (turned, work) = rest.split_at_mut(N);
        gather(values, blocks, width, &self.window);
        self.fft.process_with_scratch(values, work);
        turn(values, turned);
        self.fft.process_with_scratch(turned, work);
        let mut out = [[0f32; BANDS]; 2];
        for &(at, mirror, band, share) in &self.bins {
            let (p, q) = (turned[at], turned[mirror].conj());
            out[0][band] += (p + q).norm_sqr() * share;
            out[1][band] += (p - q).norm_sqr() * share;
        }
        out
    }

    /// How much every frequency of a grid with this many steps, half of them, adds to each band once a block is faded out.
    pub fn leakage(&self, side: usize) -> Vec<Vec<f32>> {
        let half = side / 2 + 1;
        let fade: Vec<f64> = (0..BLOCK)
            .map(|i| f64::from(self.window[i * (BLOCK + 1)]).sqrt())
            .collect();
        let spread: Vec<f64> = (0..side * BLOCK)
            .map(|apart| {
                let turn = std::f64::consts::TAU * apart as f64 / (side * BLOCK) as f64;
                let sum = |wave: fn(f64) -> f64| {
                    fade.iter()
                        .enumerate()
                        .map(|(i, w)| w * wave(turn * i as f64))
                        .sum::<f64>()
                };
                sum(f64::cos).powi(2) + sum(f64::sin).powi(2)
            })
            .collect();
        let apart = |point: usize, bin: usize| {
            spread[(point * BLOCK + side * BLOCK - bin * side) % (side * BLOCK)]
        };
        let near: Vec<f64> = (0..side * BLOCK)
            .map(|i| apart(i / BLOCK, i % BLOCK))
            .collect();
        let mut out = vec![vec![0f32; side * half]; BANDS];
        for &(at, _, band, share) in &self.bins {
            let (column, row) = (at / BLOCK, at % BLOCK);
            for (i, sum) in out[band].iter_mut().enumerate() {
                let (y, x) = (i / half, i % half);
                let mut both = near[y * BLOCK + row] * near[x * BLOCK + column];
                if x != 0 && x != side / 2 {
                    both +=
                        near[(side - y) % side * BLOCK + row] * near[(side - x) * BLOCK + column];
                }
                *sum += share * both as f32;
            }
        }
        out
    }

    /// Scales a pattern so that it has unit energy over all rings.
    pub fn normalize(&self, pattern: &mut [f32; BANDS]) {
        let sum: f32 = pattern.iter().zip(&self.weights).map(|(p, w)| p * w).sum();
        for p in pattern {
            *p /= sum.max(1e-20);
        }
    }

    /// Autocorrelation at (dy, dx) of the smooth spectrum through the band energies.
    pub fn correlation(&self, pattern: &[f32; BANDS]) -> impl Fn(i32, i32) -> f64 {
        const REACH_Y: i32 = 3;
        const REACH_X: i32 = 6;
        let log = pattern.map(|p| p.max(1e-5).ln());
        let knots = self.ring_radius.map(|r| (r + 0.01).ln());
        let mut table = [[0f64; 2 * REACH_X as usize + 1]; REACH_Y as usize + 1];
        for row in 0..BLOCK {
            for column in 0..HALF {
                let (fy, fx) = (frequency(row), column as f32 / BLOCK as f32);
                let angle = fy.atan2(fx);
                let x = (fy.hypot(fx) + 0.01).ln();
                let value: f32 = (0..4)
                    .map(|d| {
                        let share = (1.0 - angle_apart(angle, d) / (PI / 4.0)).max(0.0);
                        let at = |ring: usize| {
                            log[self.first_band[ring] + if directions(ring) == 4 { d } else { 0 }]
                        };
                        let ring = (1..RINGS - 1).find(|&i| x < knots[i]).unwrap_or(RINGS - 1);
                        let t = ((x - knots[ring - 1]) / (knots[ring] - knots[ring - 1]))
                            .clamp(0.0, 1.0);
                        share * (at(ring - 1) * (1.0 - t) + at(ring) * t)
                    })
                    .sum();
                let power = f64::from(value.exp() * mirrored(column));
                for (dy, line) in table.iter_mut().enumerate() {
                    for (i, sum) in line.iter_mut().enumerate() {
                        let phase = row * dy + column * (i + BLOCK - REACH_X as usize);
                        *sum += power * self.cosine[phase % BLOCK];
                    }
                }
            }
        }
        move |dy, dx| {
            let (dy, dx) = if dy < 0 { (-dy, -dx) } else { (dy, dx) };
            table[dy as usize][(dx + REACH_X) as usize]
        }
    }
}
