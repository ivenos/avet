use super::measure::{Features, FrameFeatures};
use super::outlook::Outlook;
use super::simd::simd;
use super::spectrum::{BANDS, Spectrum, misses};
use super::synth::{
    DRAWS, Filter, Look, MANY_DRAWS, Rounded, TAPS, Template, look, luma_draws, sample, template,
};
use rustfft::num_complex::Complex;
use std::cell::LazyCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const STRENGTHS: usize = 65;
/// Luma, on the 10-bit scale, that is black or next to it.
const BLACK: f32 = 66.0;
/// The darkest luma, 8 bits, that isn't treated as black.
const BESIDE_BLACK: u8 = 18;
const LEVELS: usize = 36;
const REFINE: usize = 2;
const FINEST_SHIFT: u8 = 11;
const REACH: usize = 10;
/// Grain a block may have at most, as a multiple of the source's grain.
const CAP: f32 = 2.0;
/// How far grain that suits single frames gives way in luma and chroma where it is too strong in motion. Compressed sources repeat grain, AV1 can't.
const MOTION: [f32; 2] = [0.4, 0.25];
/// Blocks that settle a strength.
const ENOUGH: f32 = 15.0;
/// Share of the texture that is left in the encode where motion couldn't be followed.
const UNTRACKED: f32 = 0.15;
/// Same for a whole frame that was too fast to follow.
const TOO_FAST: f32 = 0.4;
/// Same where motion was followed well.
const FOLLOWED: f32 = 0.1;
/// Share of a block's texture that changes from frame to frame where it's mostly grain.
const GRAINY: f32 = 0.45;
/// Most of the chroma texture that changes from frame to frame where motion was followed, unless it's weaker than a step.
const CHROMA_FOLLOWED: f32 = 0.4;
/// Most texture of a clean block, as a share of the usual grain at its luma.
const CLEAN: f32 = 0.2;
/// Share of what is left in the source that is also left in the encode if it's detail. Of grain, encoders keep less.
const DETAIL: f32 = 0.6;
/// Most grain where motion couldn't be followed, as a multiple of the grain at similar luma.
const NEARBY: f32 = 1.5;
/// Spread of the source's grain around its lowest fifth.
const LOWEST_FIFTH: f32 = 1.12;
/// Most growth of the grain's variance to the next brighter or darker sixteenth of the blocks.
const STEEPEST: f32 = 4.0;

type Bands = [f32; BANDS];

/// Grain of one plane in one frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaneGrain {
    pub filter: Filter,
    /// Luma, 8 bits, and strength.
    pub points: Vec<[u8; 2]>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameGrain {
    pub seed: u16,
    pub scaling_shift: u8,
    pub planes: [PlaneGrain; 3],
}

#[inline(always)]
fn ln(x: f32) -> f32 {
    let bits = x.to_bits();
    let exponent = (bits >> 23) as i32 - 127;
    let m = f32::from_bits(bits & 0x007f_ffff | 0x3f80_0000);
    // Polynomial for ln on [1, 2), off by less than 0.0001.
    let p = -1.941_064_4
        + m * (3.529_305
            + m * (-2.461_222_2 + m * (1.130_626_2 + m * (-0.288_736_9 + m * 0.031_104_01))));
    exponent as f32 * std::f32::consts::LN_2 + p
}

simd! {
/// Adds how far the logarithm of base + a * by + b is from a target.
fn add_misses(sums: &mut [f32], base: f32, a: &[f32], by: f32, b: &[f32], target: f32, weight: f32) {
    for ((sum, a), b) in sums.iter_mut().zip(a).zip(b) {
        *sum += (ln(base + a * by + b) - target).abs() * weight;
    }
}
}

simd! {
fn add_scaled(sums: &mut [f32], values: &[f32], by: f32) {
    for (sum, v) in sums.iter_mut().zip(values) {
        *sum += v * by;
    }
}
}

fn interpolate(x: f32, xs: &[f32], ys: &[f32]) -> f32 {
    let i = xs.partition_point(|&v| v <= x);
    if i == 0 {
        return ys[0];
    }
    if i == xs.len() {
        return ys[i - 1];
    }
    let t = (x - xs[i - 1]) / (xs[i] - xs[i - 1]);
    ys[i - 1] + (ys[i] - ys[i - 1]) * t
}

fn geometric(from: f32, to: f32, n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| from * (to / from).powf(i as f32 / (n - 1) as f32))
        .collect()
}

fn quantile(values: &mut [f32], q: f32) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let at = (q * (values.len() - 1) as f32).round() as usize;
    *values.select_nth_unstable_by(at, f32::total_cmp).1
}

/// Pictures hold whole values: of grain with a deviation of x, a part survives as drawn
/// and rounding adds white noise of its own.
struct Rounding {
    strengths: [f32; STRENGTHS],
    drawn: [f32; STRENGTHS],
    white: [f32; STRENGTHS],
    fine: [Vec<f32>; 3],
}

/// White noise that a texture measurement sees.
const WHITE_TEXTURE: f32 = 0.96;

impl Rounding {
    fn new() -> Self {
        // Normal density summed over the interval that rounds to k.
        let moments = |s: f64| -> (f64, f64) {
            let (mut variance, mut shared) = (0.0, 0.0);
            let density = |x: f64| (-x * x / 2.0).exp() / std::f64::consts::TAU.sqrt();
            for k in 1..=(s * 6.0) as i32 + 2 {
                let (a, b) = ((f64::from(k) - 0.5) / s, (f64::from(k) + 0.5) / s);
                let b = b.min(a + 12.0);
                let steps = 32;
                let width = (b - a) / f64::from(steps);
                let mass: f64 = (0..=steps)
                    .map(|i| {
                        let weight = if i == 0 || i == steps {
                            1.0
                        } else if i % 2 == 1 {
                            4.0
                        } else {
                            2.0
                        };
                        weight * density(a + f64::from(i) * width)
                    })
                    .sum::<f64>()
                    * width
                    / 3.0;
                variance += 2.0 * f64::from(k * k) * mass;
                shared += 2.0 * f64::from(k) * (density(a) - density(b)) * s;
            }
            let drawn = (shared / s).powi(2);
            (drawn, (variance - drawn).max(0.0))
        };
        let grid = geometric(0.05, 40.0, 200);
        let mut fine = [vec![0.0], vec![0.0], vec![0.0]];
        for s in grid {
            let (drawn, white) = moments(f64::from(s));
            fine[0].push(s);
            fine[1].push(drawn as f32);
            fine[2].push(white as f32);
        }
        let mut strengths = [0f32; STRENGTHS];
        strengths[1..].copy_from_slice(&geometric(0.1, 20.0, STRENGTHS - 1));
        Rounding {
            strengths,
            drawn: strengths.map(|x| interpolate(x, &fine[0], &fine[1])),
            white: strengths.map(|x| interpolate(x, &fine[0], &fine[2])),
            fine,
        }
    }

    fn drawn(&self, x: f32) -> f32 {
        interpolate(x, &self.fine[0], &self.fine[1])
    }

    fn white(&self, x: f32) -> f32 {
        interpolate(x, &self.fine[0], &self.fine[2])
    }
}

/// Grain of the source by luma.
struct Level {
    luma: Vec<f32>,
    variance: Vec<f32>,
    /// Texture of the source's plainest blocks, which grain can't exceed.
    plainest: Vec<f32>,
}

/// Luma where motion couldn't be followed, in groups of equal size.
struct Untracked {
    luma: Vec<f32>,
    is: Vec<bool>,
}

impl Untracked {
    /// Expects luma, which moves like chroma and loses less in the encode.
    fn new(frames: &[&Features]) -> Self {
        let mut points: Vec<[f32; 4]> = Vec::new();
        for frame in frames {
            if let Some(left) = &frame.unrepeated {
                for (i, &texture) in frame.source.iter().enumerate() {
                    if left.source[i].is_nan() {
                        continue;
                    }
                    points.push([frame.luma[i], texture, left.source[i], left.encode[i]]);
                }
            }
        }
        points.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
        let mut out = Untracked {
            luma: Vec::new(),
            is: Vec::new(),
        };
        for group in points.chunks(points.len().div_ceil(16).max(1)) {
            let mut texture: Vec<f32> = group.iter().map(|p| p[1]).collect();
            let rich = quantile(&mut texture, 0.9);
            let rich: Vec<_> = group.iter().filter(|p| p[1] >= rich).collect();
            let share = |of: usize| {
                let mut shares: Vec<f32> = rich.iter().map(|p| p[3] / p[of].max(1e-6)).collect();
                quantile(&mut shares, 0.5)
            };
            out.luma.push(group[group.len() / 2][0]);
            out.is.push(share(1) > UNTRACKED && share(2) > DETAIL);
        }
        out
    }

    fn at(&self, luma: f32) -> bool {
        let away = |i: usize| (self.luma[i] - luma).abs();
        let near = (0..self.luma.len()).min_by(|&a, &b| away(a).total_cmp(&away(b)));
        near.is_some_and(|i| self.is[i])
    }
}

impl Level {
    fn new(frames: &[&Features], untracked: &Untracked, chroma: bool) -> Self {
        let paired = frames.iter().any(|f| f.unrepeated.is_some());
        let frames: Vec<_> = frames
            .iter()
            .filter(|f| !paired || f.unrepeated.is_some())
            .collect();
        let mut points: Vec<(f32, f32, usize, f32, bool)> = Vec::new();
        for (index, frame) in frames.iter().enumerate() {
            for (i, &source) in frame.source.iter().enumerate() {
                if frame
                    .unrepeated
                    .as_ref()
                    .is_some_and(|u| u.source[i].is_nan())
                {
                    continue;
                }
                let own = frame
                    .unrepeated
                    .as_ref()
                    .map_or(source, |u| u.source[i].min(source));
                let grainy = frame.unrepeated.as_ref().is_some_and(|u| {
                    own > GRAINY * source && u.encode[i].min(frame.encode[i]) < DETAIL * own
                });
                points.push((frame.luma[i], own, index, source, grainy));
            }
        }
        if points.iter().filter(|p| p.0 > BLACK).count() > 500 {
            points.retain(|p| p.0 > BLACK);
        }
        points.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut level = Level {
            luma: Vec::new(),
            variance: Vec::new(),
            plainest: Vec::new(),
        };
        for group in points.chunks(points.len().div_ceil(16).max(1)) {
            if group.len() <= 30 && points.len() > 480 {
                continue;
            }
            let mut texture: Vec<f32> = group.iter().map(|p| p.3).collect();
            let middle = quantile(&mut texture, 0.5);
            let mut grain: Vec<f32> = group.iter().filter(|p| p.4).map(|p| p.1).collect();
            let grain = quantile(&mut grain, 0.5);
            let clean = group.iter().filter(|p| p.3 < CLEAN * grain).count();
            let all_grainy = clean < group.len() / 20;
            let textured = group.iter().filter(|p| p.3 > middle);
            let mut changes: Vec<f32> = textured.map(|p| p.1 / p.3).collect();
            let followed = quantile(&mut changes, 0.5) < CHROMA_FOLLOWED;
            let mut every: Vec<f32> = group.iter().map(|p| p.1).collect();
            let all_count = chroma && (followed || quantile(&mut every, 0.5) < 1.0);
            let calm: Vec<_> = group
                .iter()
                .filter(|p| all_count || p.3 <= middle || (all_grainy && p.4))
                .collect();
            let mut own: Vec<f32> = calm.iter().map(|p| p.1).collect();
            let mut usual = quantile(&mut own, 0.5);
            if chroma {
                // Compressed sources repeat most chroma, grain included, until a frame codes it anew.
                let mut each: Vec<f32> = (0..frames.len())
                    .map(|index| {
                        calm.iter()
                            .filter(|p| p.2 == index)
                            .map(|p| p.1)
                            .collect::<Vec<_>>()
                    })
                    .filter(|own| own.len() >= 16)
                    .map(|mut own| quantile(&mut own, 0.5))
                    .collect();
                if each.len() >= 3 {
                    usual = quantile(&mut each, 0.8);
                }
            }
            level.luma.push(group[group.len() / 2].0);
            level.variance.push(usual);
            level
                .plainest
                .push(LOWEST_FIFTH * quantile(&mut texture, 0.2));
        }
        let untracked: Vec<bool> = level.luma.iter().map(|&l| untracked.at(l)).collect();
        level.limit_untracked(&untracked);
        // Grain changes smoothly with luma, so edges next to clean areas aren't grain.
        for i in 1..level.plainest.len() {
            level.plainest[i] = level.plainest[i].min(STEEPEST * (level.plainest[i - 1] + 0.05));
        }
        for i in (1..level.plainest.len()).rev() {
            level.plainest[i - 1] =
                level.plainest[i - 1].min(STEEPEST * (level.plainest[i] + 0.05));
        }
        level
    }

    /// Limits the grain where motion couldn't be followed, as detail looks like grain there, to what similar luma shows if most of it could be followed.
    fn limit_untracked(&mut self, untracked: &[bool]) {
        let count = untracked.len();
        if untracked.iter().filter(|&&lost| lost).count() > count / 2 {
            return;
        }
        let mut lost = untracked.to_vec();
        // Some blocks of the groups next to them couldn't be followed either.
        for i in 1..count.saturating_sub(1) {
            lost[i] |= untracked[i - 1] && untracked[i + 1];
        }
        for i in 1..count {
            let steep = i + 1 < count
                && !untracked[i + 1]
                && self.variance[i] > NEARBY * self.variance[i + 1];
            lost[i] |= lost[i - 1] && steep;
        }
        for i in (0..count.saturating_sub(1)).rev() {
            let steep =
                i > 0 && !untracked[i - 1] && self.variance[i] > NEARBY * self.variance[i - 1];
            lost[i] |= lost[i + 1] && steep;
        }
        loop {
            let good: Vec<usize> = (0..count)
                .filter(|&i| !lost[i] && self.variance[i] > 0.1)
                .collect();
            let (Some(&first), Some(&last)) = (good.first(), good.last()) else {
                return;
            };
            let [luma, variance] = [&self.luma, &self.variance]
                .map(|v| good.iter().map(|&i| v[i]).collect::<Vec<_>>());
            let limit = |i: usize| NEARBY * interpolate(self.luma[i], &luma, &variance);
            // Plain areas show nothing but grain, so all of it is left there too.
            let plain: Vec<usize> = (0..count)
                .filter(|&i| lost[i] && self.variance[i] <= limit(i))
                .collect();
            if plain.is_empty() {
                let limits: Vec<f32> = (0..count)
                    .map(|i| {
                        let beyond = first.saturating_sub(i).max(i.saturating_sub(last));
                        limit(i) * NEARBY.powi(beyond as i32)
                    })
                    .collect();
                for i in (0..count).filter(|&i| lost[i]) {
                    self.variance[i] = self.variance[i].min(limits[i]);
                }
                return;
            }
            for i in plain {
                lost[i] = false;
            }
        }
    }

    fn at(&self, luma: f32) -> f32 {
        if self.luma.is_empty() {
            0.0
        } else {
            interpolate(luma, &self.luma, &self.variance)
        }
    }
}

/// How much each block and window counts: those that show grain and little else.
struct Weights {
    blocks: Vec<f32>,
    windows: Vec<f32>,
}

impl Weights {
    fn new(frame: &Features, level: &Level) -> Self {
        let ratio: Vec<f32> = frame
            .source
            .iter()
            .zip(&frame.luma)
            .map(|(s, &l)| (s + 0.05) / level.at(l).max(0.02))
            .collect();
        let cube = |limit: f32, r: f32| (limit / r).min(1.0).powi(3);
        let columns = frame.columns;
        let rows = ratio.len() / columns.max(1);
        let windows = frame
            .windows
            .iter()
            .map(|w| {
                let (row, column) = (w.block / columns, w.block % columns);
                let mut most = 0f32;
                for y in [row.wrapping_sub(2), row, row + 2] {
                    for x in [column.wrapping_sub(2), column, column + 2] {
                        if y < rows && x < columns {
                            most = most.max(ratio[y * columns + x]);
                        }
                    }
                }
                cube(2.8, most)
            })
            .collect();
        Weights {
            blocks: ratio.iter().map(|&r| cube(2.2, r)).collect(),
            windows,
        }
    }
}

/// Costs of every strength at luma levels.
struct Costs {
    values: Vec<[f32; STRENGTHS]>,
    weight: Vec<f32>,
}

impl Costs {
    fn new(levels: usize) -> Self {
        Costs {
            values: vec![[0.0; STRENGTHS]; levels],
            weight: vec![0.0; levels],
        }
    }

    fn add(&mut self, luma: f32, levels: &[f32], weight: f32, cost: &[f32; STRENGTHS]) {
        let last = levels.len() - 1;
        let luma = luma.clamp(levels[0], levels[last]);
        let i = (levels.partition_point(|&l| l <= luma).max(1) - 1).min(last - 1);
        let t = (luma - levels[i]) / (levels[i + 1] - levels[i]);
        for (at, share) in [(i, 1.0 - t), (i + 1, t)] {
            let share = share * weight;
            add_scaled(&mut self.values[at], cost, share);
            self.weight[at] += share;
        }
    }

    /// The cheapest strength per level that doesn't jump between levels.
    fn cheapest(&self) -> Vec<usize> {
        const JUMP: f32 = 0.03;
        let mut cost = self.values[0];
        let mut back = Vec::new();
        for level in &self.values[1..] {
            let mut from = [0u8; STRENGTHS];
            let mut next = [0f32; STRENGTHS];
            for (j, next) in next.iter_mut().enumerate() {
                let mut best = f32::MAX;
                for (i, c) in cost.iter().enumerate() {
                    let c = c + JUMP * i.abs_diff(j).min(16) as f32;
                    if c < best {
                        best = c;
                        from[j] = i as u8;
                    }
                }
                *next = best + level[j];
            }
            back.push(from);
            cost = next;
        }
        let mut at = (0..STRENGTHS)
            .min_by(|&a, &b| cost[a].total_cmp(&cost[b]))
            .unwrap_or(0);
        let mut path = vec![at];
        for from in back.iter().rev() {
            at = usize::from(from[at]);
            path.push(at);
        }
        path.reverse();
        path
    }
}

/// Luma levels spread by how much of the picture they cover.
fn spread(luma: &mut [f32], n: usize, gap: f32) -> Vec<f32> {
    luma.sort_unstable_by(f32::total_cmp);
    let at = |q: f32| luma[(q * (luma.len() - 1) as f32) as usize];
    let (low, high) = (at(0.002), at(0.998));
    let mut levels: Vec<f32> = (0..n)
        .map(|i| {
            let t = i as f32 / (n - 1) as f32;
            0.6 * at(0.002 + 0.996 * t) + 0.4 * (low + (high - low) * t)
        })
        .collect();
    for i in 1..n {
        levels[i] = levels[i].max(levels[i - 1] + gap);
    }
    levels.iter().map(|l| (l / 4.0).round() * 4.0).collect()
}

/// Keeps the levels that lose least when the rest is a straight line between them.
fn thin_out(
    levels: &[f32],
    path: &[usize],
    costs: &Costs,
    rounding: &Rounding,
    n: usize,
) -> (Vec<f32>, Vec<f32>) {
    let strengths = &rounding.strengths;
    let cost = |level: usize, x: f32| interpolate(x, strengths, &costs.values[level]);
    let between = |points: &[(usize, f32)]| -> f32 {
        let (from, to) = (points[0].0, points[points.len() - 1].0);
        let xs: Vec<f32> = points.iter().map(|p| levels[p.0]).collect();
        let ys: Vec<f32> = points.iter().map(|p| p.1).collect();
        (from..=to)
            .map(|k| cost(k, interpolate(levels[k], &xs, &ys)))
            .sum()
    };
    let mut points: Vec<(usize, f32)> = path
        .iter()
        .enumerate()
        .map(|(k, &x)| (k, strengths[x]))
        .collect();
    while points.len() > n {
        let worst = (1..points.len() - 1)
            .map(|i| {
                (
                    i,
                    between(&[points[i - 1], points[i + 1]]) - between(&points[i - 1..=i + 1]),
                )
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((i, _)) = worst else { break };
        points.remove(i);
    }
    for _ in 0..3 {
        for i in 0..points.len() {
            let near = i.saturating_sub(1)..(i + 2).min(points.len());
            let was = points[i].1;
            let mut best = (between(&points[near.clone()]) - 1e-6, was);
            for factor in [0.8, 0.87, 0.93, 1.07, 1.15, 1.25] {
                points[i].1 = was * factor;
                let c = between(&points[near.clone()]);
                if c < best.0 {
                    best = (c, was * factor);
                }
            }
            points[i].1 = best.1;
        }
    }
    points.iter().map(|&(k, x)| (levels[k], x)).unzip()
}

/// Taps whose noise has this pattern, from the Yule-Walker equations. Damping makes them smaller and coarse grain a bit finer.
fn taps_for(correlation: &impl Fn(i32, i32) -> f64, damping: f64) -> [f64; TAPS] {
    let offset = |i: usize| (i as i32 / 7 - 3, i as i32 % 7 - 3);
    let mut rows = [[0f64; TAPS + 1]; TAPS];
    for (i, row) in rows.iter_mut().enumerate() {
        let (ay, ax) = offset(i);
        for (j, v) in row[..TAPS].iter_mut().enumerate() {
            let (by, bx) = offset(j);
            *v = correlation(ay - by, ax - bx);
        }
        row[i] *= 1.0 + damping;
        row[TAPS] = correlation(ay, ax);
    }
    for i in 0..TAPS {
        let pivot = (i..TAPS)
            .max_by(|&a, &b| rows[a][i].abs().total_cmp(&rows[b][i].abs()))
            .unwrap_or(i);
        rows.swap(i, pivot);
        let lead = rows[i];
        for row in &mut rows[i + 1..] {
            let factor = row[i] / lead[i];
            for (v, l) in row[i..].iter_mut().zip(&lead[i..]) {
                *v -= factor * l;
            }
        }
    }
    let mut taps = [0f64; TAPS];
    for i in (0..TAPS).rev() {
        let known: f64 = (i + 1..TAPS).map(|j| rows[i][j] * taps[j]).sum();
        taps[i] = (rows[i][TAPS] - known) / rows[i][i];
    }
    taps
}

/// The filter whose noise has this pattern, damped as far as its taps need it to fit into the bitstream.
pub fn filter_for(spectrum: &Spectrum, pattern: &Bands, luma: f32, shift: Option<u8>) -> Filter {
    let correlation = spectrum.correlation(pattern);
    let mut damping = 0.002;
    loop {
        let taps = taps_for(&correlation, damping);
        let largest = taps
            .iter()
            .fold(f64::from(luma.abs()), |m, t| m.max(t.abs()));
        let shift = shift.unwrap_or(if largest < 0.992 { 7 } else { 6 });
        let whole = |t: f64| (t * f64::from(1 << shift)).round();
        if whole(largest) <= 127.0 || damping > 0.5 {
            let fitting = |t: f64| whole(t).clamp(-128.0, 127.0) as i8;
            return Filter {
                taps: taps.map(fitting),
                luma: fitting(f64::from(luma)),
                shift,
                scale: 0,
            };
        }
        damping *= 1.5;
    }
}

fn parallel<T: Send>(
    items: &mut [T],
    threads: usize,
    work: impl Fn(usize, &mut T, &mut Scratch) + Sync,
) {
    let cells: Vec<Mutex<&mut T>> = items.iter_mut().map(Mutex::new).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads.clamp(1, cells.len().max(1)) {
            scope.spawn(|| {
                let mut scratch = Vec::new();
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(Ok(mut item)) = cells.get(index).map(Mutex::lock) else {
                        break;
                    };
                    work(index, &mut item, &mut scratch);
                }
            });
        }
    });
}

type Scratch = Vec<Complex<f32>>;

struct Fitter<'a> {
    spectrum: Spectrum,
    outlook: Outlook,
    rounding: Rounding,
    depth: u8,
    threads: usize,
    plane: usize,
    level: Level,
    frames: Vec<&'a Features>,
    weights: Vec<Weights>,
    /// How much of the chroma grain follows the luma grain, as a ratio of deviations.
    follows_luma: f32,
    scale: u8,
    /// Pattern of the grain the whole scene lost.
    pattern: Option<Bands>,
    /// Texture variance that black areas lost.
    black: Option<f32>,
}

#[derive(Clone)]
struct Settled {
    filter: Filter,
    look: Look,
    /// What the filter is computed from, set off so that the drawn grain has the wanted pattern.
    aim: Bands,
    share: f32,
}

/// One filter's grain drawn and worked out. They differ by the seams between tiles, cut values and rounding.
struct Reference {
    drawn: Look,
    worked_out: Look,
}

impl Reference {
    fn correct(&self, look: &mut Look, spectrum: &Spectrum) {
        let (is, was) = (&self.drawn, &self.worked_out);
        for ((p, is), was) in look.pattern.iter_mut().zip(is.pattern).zip(was.pattern) {
            *p *= is / was;
        }
        spectrum.normalize(&mut look.pattern);
        look.deviation *= is.deviation / was.deviation;
        look.texture *= is.texture / was.texture;
    }
}

struct FrameFit {
    settled: Settled,
    costs: Costs,
}

/// Grain of one plane before the values are packed for the bitstream.
struct Fit {
    settled: Settled,
    wanted: Bands,
    luma: Vec<f32>,
    strength: Vec<f32>,
    /// Strength in black areas.
    black: Option<f32>,
}

fn usable(frame: &Features) -> f32 {
    if frame.luma.iter().filter(|&&l| l > BLACK).count() > 500.min(frame.luma.len() / 4) {
        BLACK
    } else {
        0.0
    }
}

/// Frames to measure the source's grain in, without those too fast to follow if the others were followed well.
pub fn followed(frames: &[FrameFeatures]) -> Vec<usize> {
    let left: Vec<Option<f32>> = frames
        .iter()
        .map(|[luma, ..]| {
            let detail = &luma.unrepeated.as_ref()?.encode;
            let rich = quantile(&mut luma.source.clone(), 0.98);
            let mut left: Vec<f32> = detail
                .iter()
                .zip(&luma.source)
                .filter(|(detail, texture)| **texture >= rich && !detail.is_nan())
                .map(|(detail, texture)| detail / texture.max(1e-6))
                .collect();
            Some(quantile(&mut left, 0.5))
        })
        .collect();
    let mut paired: Vec<f32> = left.iter().copied().flatten().collect();
    let others_followed = !paired.is_empty() && quantile(&mut paired, 0.25) < FOLLOWED;
    (0..frames.len())
        .filter(|&i| !others_followed || left[i].is_none_or(|l| l < TOO_FAST))
        .collect()
}

impl<'a> Fitter<'a> {
    fn new(frames: &'a [FrameFeatures], depth: u8, threads: usize, plane: usize) -> Self {
        let measured = followed(frames);
        let of = |plane: usize| -> Vec<&Features> {
            measured.iter().map(|&i| &frames[i][plane]).collect()
        };
        let level = Level::new(&of(plane), &Untracked::new(&of(0)), plane > 0);
        let frames: Vec<&Features> = frames.iter().map(|f| &f[plane]).collect();
        let mut weights: Vec<Weights> = frames
            .iter()
            .map(|_| Weights {
                blocks: Vec::new(),
                windows: Vec::new(),
            })
            .collect();
        parallel(&mut weights, threads, |i, w, _| {
            *w = Weights::new(frames[i], &level)
        });
        let mut shared = [0f64; 3];
        for (frame, weights) in frames.iter().zip(&weights) {
            for (window, &weight) in frame
                .windows
                .iter()
                .zip(&weights.windows)
                .filter(|(_, w)| **w > 0.3)
            {
                for (sum, v) in shared.iter_mut().zip(window.shared) {
                    *sum += f64::from(v * weight);
                }
            }
        }
        let c = (shared[0] / (shared[1] * shared[2]).sqrt().max(1e-9)).clamp(-0.9, 0.9) as f32;
        let black = lost_in_black(&frames);
        let spectrum = Spectrum::new();
        Fitter {
            outlook: Outlook::new(&spectrum),
            spectrum,
            rounding: Rounding::new(),
            depth,
            threads,
            plane,
            level,
            frames,
            weights,
            black,
            follows_luma: if c.abs() < 0.05 {
                0.0
            } else {
                c / (1.0 - c * c).sqrt()
            },
            scale: 0,
            pattern: None,
        }
    }

    fn window_cost(&self, encode: &Bands, log_source: &Bands, pattern: &Bands) -> [f32; STRENGTHS] {
        let mut cost = [0f32; STRENGTHS];
        let (drawn, white) = (&self.rounding.drawn, &self.rounding.white);
        for band in 0..BANDS {
            let weight = self.spectrum.weights[band];
            add_misses(
                &mut cost,
                encode[band] + 0.08,
                drawn,
                pattern[band],
                white,
                log_source[band],
                weight,
            );
        }
        cost
    }

    /// Pattern of the grain the whole scene lost.
    fn scene_pattern(&self) -> Option<Bands> {
        const MOST: usize = 3_000;
        let all = || {
            self.frames.iter().zip(&self.weights).flat_map(|(f, w)| {
                f.windows
                    .iter()
                    .enumerate()
                    .map(move |(i, v)| (f.luma[v.block], w.windows[i], v))
            })
        };
        let count = |black: f32, weight: f32| all().filter(|w| w.0 > black && w.1 > weight).count();
        let (black, weight) = [(BLACK, 0.3), (BLACK, -1.0), (0.0, -1.0)]
            .into_iter()
            .find(|&(b, w)| count(b, w) >= 200)
            .unwrap_or((0.0, -1.0));
        let step = count(black, weight).div_ceil(MOST).max(1);
        let windows: Vec<_> = all()
            .filter(|w| w.0 > black && w.1 > weight)
            .step_by(step)
            .map(|(l, _, w)| (l, w, w.source.map(|s| ln(s + 0.08))))
            .collect();
        if windows.len() < 8 {
            return None;
        }
        let mut pattern: Bands = std::array::from_fn(|b| {
            let mut lost: Vec<f32> = windows
                .iter()
                .map(|w| w.1.source[b] - w.1.encode[b])
                .collect();
            let mut source: Vec<f32> = windows.iter().map(|w| w.1.source[b] + 0.08).collect();
            quantile(&mut lost, 0.5).max(0.02 * quantile(&mut source, 0.5))
        });
        self.spectrum.normalize(&mut pattern);
        let levels = spread(
            &mut windows.iter().map(|w| w.0).collect::<Vec<_>>(),
            14,
            10.0,
        );
        let factors = geometric(0.015, 8.0, 70);
        let none = vec![0f32; factors.len()];
        for _ in 0..3 {
            let mut costs = Costs::new(levels.len());
            for (luma, window, source) in &windows {
                costs.add(
                    *luma,
                    &levels,
                    1.0,
                    &self.window_cost(&window.encode, source, &pattern),
                );
            }
            let strengths: Vec<f32> = costs
                .cheapest()
                .iter()
                .map(|&x| self.rounding.strengths[x])
                .collect();
            let grained: Vec<_> = windows
                .iter()
                .map(|(l, w, s)| (interpolate(*l, &levels, &strengths), w, s))
                .map(|(x, w, s)| (self.rounding.drawn(x), self.rounding.white(x), w, s))
                .filter(|g| g.0 > 0.02)
                .collect();
            if grained.len() < 8 {
                break;
            }
            pattern = std::array::from_fn(|b| {
                let mut sums = vec![0f32; factors.len()];
                for (drawn, white, window, source) in &grained {
                    let base = window.encode[b] + 0.08 + white;
                    add_misses(&mut sums, base, &factors, *drawn, &none, source[b], 1.0);
                }
                factors[cheapest(&sums)]
            });
            self.spectrum.normalize(&mut pattern);
        }
        Some(pattern)
    }

    fn draw(
        &self,
        filter: &Filter,
        luma: Option<&[Template]>,
        draws: usize,
        scratch: &mut Scratch,
    ) -> Look {
        look(
            &self.spectrum,
            filter,
            self.plane,
            luma,
            self.depth,
            draws,
            scratch,
        )
    }

    fn work_out(&self, filter: &Filter, below: Option<&[f32]>) -> Option<Look> {
        self.outlook.look(&self.spectrum, filter, below, self.plane)
    }

    /// Sets the aim off until the drawn grain has the wanted pattern, and keeps what came closest.
    fn settle(
        &self,
        wanted: &Bands,
        mut aim: Bands,
        mut share: f32,
        rounds: usize,
        luma: Option<&Filter>,
        reference: Option<&Reference>,
        scratch: &mut Scratch,
    ) -> Settled {
        let templates = LazyCell::new(|| luma.map(|l| luma_draws(l, self.depth, DRAWS)));
        let below = luma
            .filter(|_| reference.is_some())
            .map(|l| self.outlook.below(l));
        // All planes of a frame share one shift.
        let shift = luma.map(|l| l.shift).or((self.plane > 0).then_some(7));
        let mut best: Option<(f32, Settled)> = None;
        for round in 1..=rounds {
            let filter = Filter {
                scale: self.scale,
                ..filter_for(&self.spectrum, &aim, share, shift)
            };
            let worked_out = reference.and_then(|reference| {
                let mut look = self.work_out(&filter, below.as_deref())?;
                reference.correct(&mut look, &self.spectrum);
                Some(look)
            });
            let look = worked_out
                .unwrap_or_else(|| self.draw(&filter, templates.as_deref(), DRAWS, scratch));
            let drawn = Settled {
                filter,
                look,
                aim,
                share,
            };
            let off = misses(&drawn.look.pattern, wanted, &self.spectrum.weights);
            if round < rounds {
                for ((a, w), p) in aim.iter_mut().zip(wanted).zip(&drawn.look.pattern) {
                    *a *= (w / p.max(1e-6)).powf(0.7);
                }
                let c = drawn.look.luma_correlation.clamp(-0.99, 0.99);
                let is = c / (1.0 - c * c).sqrt();
                if is * share > 0.0 {
                    share = (share * (self.follows_luma / is).clamp(0.4, 2.5)).clamp(-0.95, 0.95);
                }
            }
            if best.as_ref().is_none_or(|b| off < b.0) {
                best = Some((off, drawn));
            }
        }
        best.expect("at least one round").1
    }

    fn strength_costs(&self, frame: usize, levels: &[f32], look: &Look) -> Costs {
        let mut costs = Costs::new(levels.len());
        let features = self.frames[frame];
        let black = usable(features);
        let grain = self.textures(look.texture);
        for (i, &luma) in features
            .luma
            .iter()
            .enumerate()
            .filter(|(_, l)| **l > black)
        {
            let source = ln(features.source[i] + 0.05);
            let encode = features.encode[i] + 0.05;
            let mut cost = [0f32; STRENGTHS];
            add_misses(
                &mut cost,
                encode,
                &grain,
                1.0,
                &[0.0; STRENGTHS],
                source,
                1.0,
            );
            costs.add(luma, levels, self.weights[frame].blocks[i], &cost);
        }
        costs
    }

    /// Texture variance that grain of every strength adds.
    fn textures(&self, texture: f32) -> [f32; STRENGTHS] {
        std::array::from_fn(|i| {
            self.rounding.drawn[i] * texture + self.rounding.white[i] * WHITE_TEXTURE
        })
    }

    /// By luma, the texture variance of lost grain on top of detail, which only shows as change from frame to frame.
    fn on_detail(&self, levels: &[f32]) -> Vec<f32> {
        const MATCHED: f32 = 0.1;
        let mut lost: Vec<Vec<f32>> = levels.iter().map(|_| Vec::new()).collect();
        for features in &self.frames {
            let Some(unrepeated) = &features.unrepeated else {
                continue;
            };
            let black = usable(features);
            for (i, &luma) in features.luma.iter().enumerate() {
                let source = unrepeated.source[i];
                if luma > black && source < MATCHED * features.source[i] {
                    let level = levels.partition_point(|&l| l <= luma).max(1) - 1;
                    lost[level].push((source - unrepeated.encode[i]).max(0.0));
                }
            }
        }
        let (near, lost): (Vec<f32>, Vec<f32>) = levels
            .iter()
            .zip(&mut lost)
            .filter(|(_, lost)| lost.len() >= 8)
            .map(|(&luma, lost)| {
                let plainest = interpolate(luma, &self.level.luma, &self.level.plainest);
                (luma, quantile(lost, 0.5).min(plainest))
            })
            .unzip();
        if near.is_empty() {
            return vec![0.0; levels.len()];
        }
        levels
            .iter()
            .map(|&l| interpolate(l, &near, &lost))
            .collect()
    }

    /// Adds what the frames around say, and a limit at the grain the source has.
    fn with_neighbors(
        &self,
        fits: &[FrameFit],
        on_detail: &[f32],
        frame: usize,
        levels: &[f32],
    ) -> Costs {
        let own = &fits[frame];
        let mut out = Costs::new(levels.len());
        for (level, luma) in levels.iter().enumerate() {
            let mut near = [0f32; STRENGTHS];
            let mut weight = 0.0;
            for (k, fit) in around(fits, frame) {
                weight += k * fit.costs.weight[level];
                for (n, c) in near.iter_mut().zip(&fit.costs.values[level]) {
                    *n += k * c;
                }
            }
            let share = weight.min(ENOUGH) / weight.max(1.0);
            let missing = (ENOUGH - own.costs.weight[level] - weight * share).max(0.0);
            let lost = on_detail[level];
            let most = (CAP * self.level.at(*luma)).max(1.2 * lost * missing / ENOUGH) + 0.02;
            let grain = self.textures(own.settled.look.texture);
            for i in 0..STRENGTHS {
                let over = if i == 0 {
                    0.0
                } else {
                    (grain[i] / most - 1.0).max(0.0)
                };
                out.values[level][i] = own.costs.values[level][i]
                    + near[i] * share
                    + (ln(lost + 0.05) - ln(grain[i] + 0.05)).max(0.0) * missing
                    + over * (20.0 + own.costs.weight[level]);
            }
        }
        out
    }

    /// Halvings of the noise that keep this plane's grain clear of the decoder's limits, and the most that still leave it strong enough.
    fn scales(&self) -> Option<(u8, u8)> {
        let pattern = self.pattern?;
        let limit = (128u32 << (self.depth - 8)) as f32;
        let level = self.level.variance.iter().copied().fold(0f32, f32::max);
        let shift = (self.plane > 0).then_some(7);
        let looks = [0, 1, 2, 3].map(|scale| {
            let filter = Filter {
                scale,
                ..filter_for(&self.spectrum, &pattern, 0.0, shift)
            };
            look(
                &self.spectrum,
                &filter,
                0,
                None,
                self.depth,
                DRAWS,
                &mut Vec::new(),
            )
        });
        let clear = looks.iter().position(|l| l.deviation < 0.24 * limit);
        let strong = looks
            .iter()
            .rposition(|l| l.deviation > 1.5 * (level / l.texture).sqrt());
        Some((clear.unwrap_or(3) as u8, strong.unwrap_or(0) as u8))
    }

    /// By luma, the change of strength that makes up for the grain the source repeats from frame to frame.
    fn motion(&self, levels: &[f32], fits: &[Fit]) -> Vec<f32> {
        let coarse: Vec<f32> = levels.iter().step_by(5).copied().collect();
        let (mut single, mut moving) = (Costs::new(coarse.len()), Costs::new(coarse.len()));
        let grain = self.textures(fits[0].settled.look.texture);
        for (features, weights) in self.frames.iter().zip(&self.weights) {
            let Some(unrepeated) = &features.unrepeated else {
                continue;
            };
            let black = usable(features);
            let compared = unrepeated.source.iter().filter(|v| !v.is_nan()).count();
            let stands_for = unrepeated.source.len() as f32 / compared.max(1) as f32;
            for (i, &luma) in features.luma.iter().enumerate() {
                if luma <= black || weights.blocks[i] <= 0.3 || unrepeated.source[i].is_nan() {
                    continue;
                }
                let one = (&mut single, features.source[i], features.encode[i]);
                let two = (&mut moving, unrepeated.source[i], unrepeated.encode[i]);
                for (costs, source, encode) in [one, two] {
                    let mut cost = [0f32; STRENGTHS];
                    add_misses(
                        &mut cost,
                        encode + 0.05,
                        &grain,
                        1.0,
                        &[0.0; STRENGTHS],
                        ln(source + 0.05),
                        1.0,
                    );
                    costs.add(luma, &coarse, weights.blocks[i] * stands_for, &cost);
                }
            }
        }
        let share = MOTION[usize::from(self.plane > 0)];
        let ratios: Vec<f32> = (0..coarse.len())
            .map(|k| {
                if single.weight[k] < 20.0 {
                    return 1.0;
                }
                let [single, moving] = [&single, &moving]
                    .map(|c| self.rounding.strengths[cheapest(&c.values[k])].max(0.1));
                let ratio = (moving / single).clamp(0.4, 1.6).powf(share);
                let chosen = fits
                    .iter()
                    .map(|f| interpolate(coarse[k], &f.luma, &f.strength))
                    .sum::<f32>()
                    / fits.len() as f32;
                (single * ratio / chosen.max(0.05)).clamp(ratio.min(1.0), ratio.max(1.0))
            })
            .collect();
        levels
            .iter()
            .map(|&l| interpolate(l, &coarse, &ratios))
            .collect()
    }

    fn fit(&self, below: Option<&[Fit]>) -> Option<Vec<Fit>> {
        let pattern = self.pattern?;
        let luma_filter = |frame: usize| below.map(|b| &b[frame].settled.filter);
        // Unshaped luma grain has a deviation of about an eighth of the value range.
        let share = below.map_or(0.0, |b| {
            let plain = (1u32 << (self.depth - 3)) as f32 / f32::from(1u16 << self.scale);
            (self.follows_luma * plain / b[0].settled.look.deviation).clamp(-0.9, 0.9)
        });
        let luma = luma_filter(0);
        let mut start = self.settle(&pattern, pattern, share, 5, luma, None, &mut Vec::new());
        let below = luma.map(|l| self.outlook.below(l));
        let reference = self
            .work_out(&start.filter, below.as_deref())
            .map(|worked_out| {
                let templates = luma.map(|l| luma_draws(l, self.depth, MANY_DRAWS));
                let scratch = &mut Vec::new();
                let drawn = self.draw(&start.filter, templates.as_deref(), MANY_DRAWS, scratch);
                Reference { drawn, worked_out }
            });
        if let Some(reference) = &reference {
            start.look = reference.drawn.clone();
        }

        let bright: Vec<f32> = self
            .frames
            .iter()
            .flat_map(|f| {
                let black = usable(f);
                f.luma.iter().copied().filter(move |&l| l > black)
            })
            .collect();
        let levels = spread(&mut { bright }, LEVELS, 5.0);
        let mut fits: Vec<FrameFit> = (0..self.frames.len())
            .map(|_| FrameFit {
                settled: start.clone(),
                costs: Costs::new(0),
            })
            .collect();
        parallel(&mut fits, self.threads, |frame, fit, _| {
            fit.costs = self.strength_costs(frame, &levels, &start.look)
        });
        let on_detail = self.on_detail(&levels);
        let mut wanted = Vec::new();
        for (rounds, most) in [(1, f32::MAX), (2, 3.0)] {
            wanted = self.frame_patterns(&fits, &on_detail, &levels, &pattern);
            parallel(&mut fits, self.threads, |frame, fit, scratch| {
                let wanted = &wanted[frame];
                let mut aim = fit.settled.aim;
                for ((a, w), p) in aim.iter_mut().zip(wanted).zip(&fit.settled.look.pattern) {
                    *a *= (w / p.max(1e-6)).clamp(1.0 / most, most);
                }
                fit.settled = self.settle(
                    wanted,
                    aim,
                    fit.settled.share,
                    rounds,
                    luma_filter(frame),
                    reference.as_ref(),
                    scratch,
                );
                fit.costs = self.strength_costs(frame, &levels, &fit.settled.look);
            });
        }

        let mut out: Vec<Option<Fit>> = (0..fits.len()).map(|_| None).collect();
        parallel(&mut out, self.threads, |frame, out, _| {
            let costs = self.with_neighbors(&fits, &on_detail, frame, &levels);
            let most =
                if self.plane == 0 { 14 } else { 10 } - if self.black.is_some() { 2 } else { 0 };
            let (luma, strength) =
                thin_out(&levels, &costs.cheapest(), &costs, &self.rounding, most);
            let settled = fits[frame].settled.clone();
            let black = self.black.map(|lost| (lost / settled.look.texture).sqrt());
            *out = Some(Fit {
                settled,
                wanted: wanted[frame],
                luma,
                strength,
                black,
            });
        });
        let mut out: Vec<Fit> = out.into_iter().collect::<Option<_>>()?;
        let motion = self.motion(&levels, &out);
        for fit in &mut out {
            for (l, s) in fit.luma.iter().zip(&mut fit.strength) {
                *s *= interpolate(*l, &levels, &motion);
            }
        }
        Some(out)
    }

    /// Pattern of the grain each frame lost, held close to its scene and the frames around it.
    fn frame_patterns(
        &self,
        fits: &[FrameFit],
        on_detail: &[f32],
        levels: &[f32],
        fallback: &Bands,
    ) -> Vec<Bands> {
        const SCENE: f32 = 400.0;
        const NEIGHBORS: f32 = 200.0;
        const FACTORS: usize = 72;
        let factors = geometric(0.01, 10.0, FACTORS);
        let none = [0f32; FACTORS];
        type Sums = Vec<[f32; FACTORS]>;
        let mut own: Vec<(Sums, f32)> = fits
            .iter()
            .map(|_| (vec![[0.0; FACTORS]; BANDS], 0.0))
            .collect();
        parallel(&mut own, self.threads, |frame, (sums, count), _| {
            let path = self
                .with_neighbors(fits, on_detail, frame, levels)
                .cheapest();
            let strengths: Vec<f32> = path.iter().map(|&x| self.rounding.strengths[x]).collect();
            let features = self.frames[frame];
            let grained: Vec<_> = features
                .windows
                .iter()
                .zip(&self.weights[frame].windows)
                .filter(|(w, weight)| features.luma[w.block] > BLACK && **weight > 0.3)
                .map(|(w, _)| (interpolate(features.luma[w.block], levels, &strengths), w))
                .map(|(x, w)| (self.rounding.drawn(x), self.rounding.white(x), w))
                .filter(|g| g.0 > 0.02)
                .collect();
            if grained.len() < 20.min(features.windows.len() / 4) {
                return;
            }
            *count = grained.len() as f32;
            for (drawn, white, window) in grained {
                for (band, sums) in sums.iter_mut().enumerate() {
                    let base = window.encode[band] + 0.08 + white;
                    let source = ln(window.source[band] + 0.08);
                    add_misses(sums, base, &factors, drawn, &none, source, 1.0);
                }
            }
        });
        let total: f32 = own.iter().map(|o| o.1).sum();
        if total < 100.0 {
            return vec![*fallback; fits.len()];
        }
        let mut scene = vec![[0f32; FACTORS]; BANDS];
        for (sums, _) in &own {
            for (all, sum) in scene.iter_mut().flatten().zip(sums.iter().flatten()) {
                *all += sum / total;
            }
        }
        let patterns = (0..own.len()).map(|frame| {
            let from = frame.saturating_sub(REACH);
            let near: Vec<_> = own[from..(frame + REACH + 1).min(own.len())]
                .iter()
                .enumerate()
                .filter(|(i, _)| from + i != frame)
                .map(|(i, o)| (closeness((from + i).abs_diff(frame)), o))
                .collect();
            let weight: f32 = near.iter().map(|(k, o)| k * o.1).sum();
            let share = weight.min(NEIGHBORS) / weight.max(1.0);
            let mut pattern: Bands = std::array::from_fn(|band| {
                let mut sums = own[frame].0[band];
                for (i, sum) in sums.iter_mut().enumerate() {
                    let around: f32 = near.iter().map(|(k, o)| k * o.0[band][i]).sum();
                    *sum += scene[band][i] * SCENE + around * share;
                }
                factors[cheapest(&sums)]
            });
            self.spectrum.normalize(&mut pattern);
            pattern
        });
        patterns.collect()
    }
}

fn closeness(distance: usize) -> f32 {
    (-(distance as f32) / 1.5).exp()
}

fn cheapest(costs: &[f32]) -> usize {
    (0..costs.len())
        .min_by(|&a, &b| costs[a].total_cmp(&costs[b]))
        .unwrap_or(0)
}

fn around(fits: &[FrameFit], frame: usize) -> impl Iterator<Item = (f32, &FrameFit)> {
    let from = frame.saturating_sub(REACH);
    fits[from..(frame + REACH + 1).min(fits.len())]
        .iter()
        .enumerate()
        .map(move |(i, fit)| ((from + i).abs_diff(frame), fit))
        .filter(|(d, _)| *d > 0)
        .map(|(d, fit)| (closeness(d), fit))
}

/// The film grain that brings back what the encode of one scene lost.
pub fn fit(
    frames: &[FrameFeatures],
    depth: u8,
    threads: usize,
    first_frame: u64,
) -> Vec<FrameGrain> {
    let mut planes: [Option<Vec<Fit>>; 3] = [None, None, None];
    let mut fitters: Vec<Fitter> = (0..3)
        .map(|plane| Fitter::new(frames, depth, threads, plane))
        .collect();
    parallel(&mut fitters, threads, |_, fitter, _| {
        fitter.pattern = fitter.scene_pattern()
    });
    let scales: Vec<(u8, u8)> = fitters.iter().filter_map(Fitter::scales).collect();
    let clear = scales.iter().map(|s| s.0).max().unwrap_or(0);
    let strong = scales.iter().map(|s| s.1).min().unwrap_or(0);
    for (plane, fitter) in fitters.iter_mut().enumerate() {
        fitter.scale = clear.min(strong);
        planes[plane] = fitter.fit(planes[0].as_deref().filter(|_| plane > 0));
    }
    let spectrum = Spectrum::new();
    let mut out = vec![FrameGrain::default(); frames.len()];
    parallel(&mut out, threads, |frame, out, scratch| {
        let fits: [Option<&Fit>; 3] =
            std::array::from_fn(|p| planes[p].as_ref().map(|fits| &fits[frame]));
        *out = pack(
            fits,
            depth,
            first_frame + frame as u64,
            &spectrum,
            &fitters[0].rounding,
            scratch,
        );
    });
    for frame in (1..frames.len()).filter(|&frame| frames[frame][0].shown_again) {
        out[frame] = out[frame - 1].clone();
    }
    out
}

/// Texture variance that black areas lost, if the scene has any. Bars must stay clean below a grainy picture.
fn lost_in_black(frames: &[&Features]) -> Option<f32> {
    let blocks: usize = frames.iter().map(|f| f.luma.len()).sum();
    let mut lost: Vec<f32> = frames
        .iter()
        .flat_map(|f| f.luma.iter().zip(f.source.iter().zip(&f.encode)))
        .filter(|(l, _)| **l < BLACK)
        .map(|(_, (s, e))| (s - e).max(0.0))
        .collect();
    if lost.len() * 50 > blocks {
        return Some(quantile(&mut lost, 0.5));
    }
    let barred = frames.iter().filter(|f| f.bars).count();
    (2 * barred > frames.len()).then_some(0.0)
}

/// None comes back within 65,535 frames, or the grain would stand still.
pub fn seed(frame: u64) -> u16 {
    // Seed 0 draws no noise, and only 0 is mixed to 0.
    let x = (frame % 65_535 + 1) as u16;
    let x = x.wrapping_mul(0x9e37);
    let x = (x ^ (x >> 8)).wrapping_mul(0x6255);
    x ^ (x >> 7)
}

struct Draw {
    seed: u16,
    /// Halvings on top of those of the scene.
    finer: u8,
    depth: u8,
}

struct Drawn {
    filter: Filter,
    template: Template,
    texture: f32,
    off: f32,
}

/// Draws a plane, sets its filter off for what the seed makes of it and keeps what comes closest to the wanted pattern.
fn refine(
    fit: &Fit,
    draw: &Draw,
    plane: usize,
    luma: Option<&Template>,
    spectrum: &Spectrum,
    scratch: &mut Scratch,
) -> Drawn {
    let Settled {
        mut filter,
        mut aim,
        share,
        ..
    } = fit.settled;
    filter.scale += draw.finer;
    let mut best: Option<Drawn> = None;
    for round in 0..=REFINE {
        let template = template(&filter, draw.seed, plane, luma, draw.depth);
        let (mut pattern, texture) = sample(spectrum, &template, scratch);
        spectrum.normalize(&mut pattern);
        let off = misses(&pattern, &fit.wanted, &spectrum.weights);
        if best.as_ref().is_none_or(|b| off < b.off) {
            best = Some(Drawn {
                filter,
                template,
                texture,
                off,
            });
        }
        if round < REFINE {
            for ((a, w), p) in aim.iter_mut().zip(&fit.wanted).zip(&pattern) {
                *a *= (w / p.max(1e-6)).sqrt();
            }
            filter = Filter {
                scale: filter.scale,
                ..filter_for(spectrum, &aim, share, Some(filter.shift))
            };
        }
    }
    best.expect("at least one round")
}

/// What a strength is multiplied with so that the drawn grain has the texture the fit counts on.
fn drawn_gain(fit: &Fit, drawn: &Drawn, finer: u8) -> f32 {
    let look = &fit.settled.look;
    let deviation = look.deviation / f32::from(1u8 << finer);
    let wanted = look.texture * deviation * deviation;
    (wanted / drawn.texture.max(1e-6)).sqrt().clamp(0.4, 2.5) / deviation
}

/// What a decoder has to multiply the drawn template with for every strength of the fit. Most of weak grain rounds to nothing.
fn factors(fit: &Fit, drawn: &Drawn, gain: f32, rounding: &Rounding) -> Vec<f32> {
    const WEAK: f32 = 1.0;
    let is_weak = |s: f32| s > 0.0 && s < WEAK;
    let rounded = fit
        .strength
        .iter()
        .any(|&s| is_weak(s))
        .then(|| Rounded::new(&drawn.template));
    let texture =
        |s: f32| rounding.drawn(s) * fit.settled.look.texture + rounding.white(s) * WHITE_TEXTURE;
    fit.strength
        .iter()
        .map(|&s| {
            let rounded = rounded.as_ref().filter(|_| is_weak(s));
            rounded
                .and_then(|r| r.factor(texture(s)))
                .unwrap_or(s * gain)
        })
        .collect()
}

/// More halvings of the noise, as far as the strengths leave room for them. Weak ones are small whole numbers otherwise.
fn halvings(fits: [Option<&Fit>; 3], depth: u8) -> u8 {
    // Of the 12 bits the noise has in AV1.
    const MOST_CUT: u8 = 5;
    const ROOM: f32 = 230.0;
    let mut most = MOST_CUT;
    let mut largest = 0f32;
    for fit in fits.into_iter().flatten() {
        most = most.min(MOST_CUT.saturating_sub(12 - depth + fit.settled.filter.scale));
        for s in &fit.strength {
            largest = largest.max(s / fit.settled.look.deviation);
        }
    }
    (0..=most)
        .rev()
        .find(|&by| largest * f32::from(1u16 << (FINEST_SHIFT + by)) <= ROOM)
        .unwrap_or(0)
}

/// Sets the filters off for what the frame's seed draws and evens out what is left in the strength.
fn pack(
    fits: [Option<&Fit>; 3],
    depth: u8,
    frame: u64,
    spectrum: &Spectrum,
    rounding: &Rounding,
    scratch: &mut Scratch,
) -> FrameGrain {
    let draw = Draw {
        seed: seed(frame),
        finer: halvings(fits, depth),
        depth,
    };
    let mut planes: [Option<Drawn>; 3] = [None, None, None];
    for (plane, fit) in fits.iter().enumerate() {
        let Some(fit) = fit else { continue };
        let luma = planes[0].as_ref().map(|l| &l.template);
        planes[plane] = Some(refine(fit, &draw, plane, luma, spectrum, scratch));
    }
    let gains: [f32; 3] = std::array::from_fn(|plane| {
        let both = fits[plane].zip(planes[plane].as_ref());
        both.map_or(1.0, |(fit, drawn)| drawn_gain(fit, drawn, draw.finer))
    });

    let scaled: [Vec<(u8, f32)>; 3] = std::array::from_fn(|plane| {
        let Some((fit, drawn)) = fits[plane].zip(planes[plane].as_ref()) else {
            return Vec::new();
        };
        let to_eight = |l: &f32| (l / 4.0).round().clamp(0.0, 255.0) as u8;
        let factors = factors(fit, drawn, gains[plane], rounding);
        fit.luma.iter().map(to_eight).zip(factors).collect()
    });
    let largest = scaled.iter().flatten().fold(0f32, |m, p| m.max(p.1));
    let scaling_shift = (8..=FINEST_SHIFT)
        .rev()
        .find(|&s| largest * f32::from(1u16 << s) <= 255.0)
        .unwrap_or(8);
    let planes = std::array::from_fn(|plane| {
        let (Some(fit), Some(drawn)) = (fits[plane], &planes[plane]) else {
            return PlaneGrain::default();
        };
        let filter = drawn.filter;
        let mut points: Vec<[u8; 2]> = scaled[plane]
            .iter()
            .map(|&(l, s)| {
                [
                    l,
                    (s * f32::from(1u16 << scaling_shift)).round().min(255.0) as u8,
                ]
            })
            .collect();
        points.dedup_by_key(|p| p[0]);
        if points.iter().all(|p| p[1] == 0) {
            points.clear();
            return PlaneGrain { filter, points };
        }
        if let Some(black) = fit.black {
            let lowest = points
                .iter()
                .rev()
                .find(|p| p[0] <= BESIDE_BLACK)
                .unwrap_or(&points[0])[1];
            let black = black * gains[plane] * f32::from(1u16 << scaling_shift);
            points.retain(|p| p[0] > BESIDE_BLACK);
            points.splice(
                ..0,
                [
                    [16, (black.round() as u8).min(lowest)],
                    [BESIDE_BLACK, lowest],
                ],
            );
        }
        PlaneGrain { filter, points }
    });
    FrameGrain {
        seed: draw.seed,
        scaling_shift,
        planes,
    }
}
