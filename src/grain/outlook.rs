use super::simd::simd;
use super::spectrum::{BANDS, BLOCK, Spectrum};
use super::synth::{Filter, Look, TAPS};
use std::f64::consts::TAU;

/// Frequencies of one plane, half of them because the others mirror them, and what each adds to a look.
struct Grid {
    side: usize,
    waves: Vec<[Vec<f32>; 2]>,
    bands: Vec<Vec<f32>>,
    texture: Vec<f32>,
    count: Vec<f32>,
}

impl Grid {
    fn new(side: usize, spectrum: &Spectrum) -> Self {
        let half = side / 2 + 1;
        let place = |i: usize| (i / half, i % half);
        let waves = (0..TAPS)
            .map(|tap| {
                let (dy, dx) = ((tap / 7) as f64 - 3.0, (tap % 7) as f64 - 3.0);
                let phase = |i: usize| {
                    let (y, x) = place(i);
                    TAU * (y as f64 * dy + x as f64 * dx) / side as f64
                };
                [
                    (0..side * half).map(|i| phase(i).cos() as f32).collect(),
                    (0..side * half).map(|i| phase(i).sin() as f32).collect(),
                ]
            })
            .collect();
        let count: Vec<f32> = (0..side * half)
            .map(|i| {
                if i % half == 0 || i % half == side / 2 {
                    1.0
                } else {
                    2.0
                }
            })
            .collect();
        let texture = (0..side * half)
            .map(|i| {
                let (y, x) = place(i);
                let blur = |k: usize| {
                    let f = k.min(side - k) as f64 / side as f64;
                    (-2.0 * (std::f64::consts::PI * 2.0 * f).powi(2)).exp()
                };
                count[i] * (1.0 - blur(y) * blur(x)).powi(2) as f32
            })
            .collect();
        Grid {
            side,
            waves,
            bands: spectrum.leakage(side),
            texture,
            count,
        }
    }

    /// How much the filter raises every frequency of white noise, and the real part of its response.
    fn respond(&self, filter: &Filter) -> [Vec<f32>; 2] {
        let mut parts = [vec![1f32; self.count.len()], vec![0f32; self.count.len()]];
        for (&tap, waves) in filter
            .taps
            .iter()
            .zip(&self.waves)
            .filter(|(t, _)| **t != 0)
        {
            let by = -f32::from(tap) / f32::from(1u16 << filter.shift);
            for (part, wave) in parts.iter_mut().zip(waves) {
                add_wave(part, wave, by);
            }
        }
        let [re, im] = parts;
        let power: Vec<f32> = re
            .iter()
            .zip(&im)
            .map(|(a, b)| 1.0 / (a * a + b * b).max(1e-6))
            .collect();
        let real = re.iter().zip(&power).map(|(a, p)| a * p).collect();
        [power, real]
    }
}

simd! {
fn add_wave(sums: &mut [f32], wave: &[f32], by: f32) {
    for (sum, w) in sums.iter_mut().zip(wave) {
        *sum += w * by;
    }
}
}

simd! {
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0f32; 8];
    let ((a, rest_a), (b, rest_b)) = (a.as_chunks::<8>(), b.as_chunks::<8>());
    for (a, b) in a.iter().zip(b) {
        for i in 0..8 {
            sums[i] += a[i] * b[i];
        }
    }
    sums.iter().sum::<f32>() + rest_a.iter().zip(rest_b).map(|(a, b)| a * b).sum::<f32>()
}
}

pub struct Outlook {
    luma: Grid,
    chroma: Grid,
}

impl Outlook {
    pub fn new(spectrum: &Spectrum) -> Self {
        Outlook {
            luma: Grid::new(2 * BLOCK, spectrum),
            chroma: Grid::new(BLOCK, spectrum),
        }
    }

    /// Spectrum of the luma grain below a chroma plane, averaged over four pixels.
    pub fn below(&self, luma: &Filter) -> Vec<f32> {
        let [power, _] = self.luma.respond(luma);
        let side = self.luma.side as isize;
        let half = side / 2 + 1;
        let (small, small_half) = (self.chroma.side as isize, self.chroma.side as isize / 2 + 1);
        (0..small * small_half)
            .map(|i| {
                let (y, x) = (i / small_half, i % small_half);
                let mut sum = 0.0;
                for (y, x) in [
                    (y, x),
                    (y + small, x),
                    (y, x - small),
                    (y + small, x - small),
                ] {
                    let kept = |k: isize| {
                        (std::f64::consts::PI * k as f64 / side as f64)
                            .cos()
                            .powi(2) as f32
                    };
                    let (row, column) = if x < 0 {
                        ((-y).rem_euclid(side), -x)
                    } else {
                        (y, x)
                    };
                    sum += kept(y) * kept(x) * power[(row * half + column) as usize];
                }
                sum / 4.0
            })
            .collect()
    }

    /// Nothing for grain so coarse or regular that the small template of a decoder shows it differently.
    pub fn look(
        &self,
        spectrum: &Spectrum,
        filter: &Filter,
        below: Option<&[f32]>,
        plane: usize,
    ) -> Option<Look> {
        const HIGHEST_PEAK: f32 = 24.0;
        let grid = if plane == 0 { &self.luma } else { &self.chroma };
        let [mut power, real] = grid.respond(filter);
        let mut luma_correlation = 0.0;
        if let Some(below) = below {
            let share = f32::from(filter.luma) / f32::from(1u16 << filter.shift);
            for (p, b) in power.iter_mut().zip(below) {
                *p *= 1.0 + share * share * b;
            }
            let both: f32 = below
                .iter()
                .zip(&real)
                .zip(&grid.count)
                .map(|((b, r), c)| b * r * c)
                .sum();
            luma_correlation =
                share * both / (dot(below, &grid.count) * dot(&power, &grid.count)).sqrt();
        }
        let total = dot(&power, &grid.count);
        let mean = total / (grid.side * grid.side) as f32;
        if power.iter().any(|&p| p > HIGHEST_PEAK * mean) {
            return None;
        }
        let mut pattern: [f32; BANDS] = std::array::from_fn(|b| dot(&power, &grid.bands[b]));
        spectrum.normalize(&mut pattern);
        Some(Look {
            pattern,
            deviation: mean.sqrt(),
            texture: dot(&power, &grid.texture) / total,
            luma_correlation,
        })
    }
}
