use super::simd::simd;
use super::spectrum::BLOCK;

/// Texture blocks overlap by half.
pub const STEP: usize = BLOCK / 2;

/// Bits below the whole value of a sample, as many as fit beside the sum of two samples.
pub fn fraction(depth: u8) -> u32 {
    14 - u32::from(depth)
}

const REACH: usize = 6;
/// Gaussian with sigma 2, in 32768ths.
const KERNEL: [i16; REACH + 1] = [6544, 5774, 3969, 2124, 885, 287, 73];

/// Weighted sum of a line and those at equal distances around it.
fn weigh(lines: &[&[i16]; 2 * REACH + 1], out: &mut [i16]) {
    let part = |value: i16, of: i16| ((i32::from(value) * i32::from(of) + (1 << 14)) >> 15) as i16;
    #[cfg(target_arch = "x86_64")]
    let done = if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has AVX2.
        unsafe { weigh_wide(lines, out) }
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    for (x, out) in out.iter_mut().enumerate().skip(done) {
        *out = part(lines[REACH][x], KERNEL[0]);
        for d in 1..=REACH {
            *out += part(lines[REACH - d][x] + lines[REACH + d][x], KERNEL[d]);
        }
    }
}

/// `weigh` for as many samples as fill whole vectors; returns how many. The compiler doesn't find `_mm256_mulhrs_epi16` itself.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn weigh_wide(lines: &[&[i16]; 2 * REACH + 1], out: &mut [i16]) -> usize {
    use std::arch::x86_64::*;
    const WIDE: usize = 16;
    let kernel = KERNEL.map(|k| _mm256_set1_epi16(k));
    let lines = lines.map(|line| &line.as_chunks::<WIDE>().0[..out.len() / WIDE]);
    let (out, _) = out.as_chunks_mut::<WIDE>();
    for (i, out) in out.iter_mut().enumerate() {
        // SAFETY: the array is as long as the vector.
        let line = |line: usize| unsafe { _mm256_loadu_si256(lines[line][i].as_ptr().cast()) };
        let mut sum = _mm256_mulhrs_epi16(line(REACH), kernel[0]);
        for (d, &weight) in kernel.iter().enumerate().skip(1) {
            let both = _mm256_add_epi16(line(REACH - d), line(REACH + d));
            sum = _mm256_add_epi16(sum, _mm256_mulhrs_epi16(both, weight));
        }
        // SAFETY: the array is as long as the vector.
        unsafe { _mm256_storeu_si256(out.as_mut_ptr().cast(), sum) };
    }
    WIDE * out.len()
}

fn mirror(i: isize, n: usize) -> usize {
    let last = n as isize - 1;
    let i = i.abs();
    (if i > last { 2 * last - i } else { i }).clamp(0, last) as usize
}

/// Fine texture of a plane: what a Gaussian blur with sigma 2 and mirrored edges takes away.
pub fn fine(plane: &[i16], width: usize, height: usize) -> Vec<i16> {
    let mut out = Vec::with_capacity(plane.len());
    let mut padded = vec![0i16; width + 2 * REACH];
    let mut soft = vec![0i16; width];
    for y in 0..height {
        let rows = std::array::from_fn(|i| {
            &plane[mirror((y + i) as isize - REACH as isize, height) * width..][..width]
        });
        weigh(&rows, &mut padded[REACH..REACH + width]);
        for i in 0..REACH {
            padded[i] = padded[REACH + mirror(i as isize - REACH as isize, width)];
            padded[REACH + width + i] = padded[REACH + mirror((width + i) as isize, width)];
        }
        weigh(&std::array::from_fn(|i| &padded[i..i + width]), &mut soft);
        out.extend(
            rows[REACH]
                .iter()
                .zip(&soft)
                .map(|(p, s)| p.wrapping_sub(*s)),
        );
    }
    out
}

/// One value per texture block.
pub struct Blocks {
    pub values: Vec<f32>,
    pub columns: usize,
    pub rows: usize,
}

simd! {
/// Sums of the products of two planes and of the first one alone over cells of STEP by STEP pixels.
fn cells(a: &[i16], b: &[i16], width: usize) -> [Vec<f32>; 2] {
    let (columns, rows) = (width / STEP, a.len() / width / STEP);
    let mut out = [const { Vec::new() }; 2].map(|_: Vec<f32>| vec![0f32; columns * rows]);
    let [products, sums] = &mut out;
    for (y, (a, b)) in a.chunks_exact(width).zip(b.chunks_exact(width)).take(rows * STEP).enumerate() {
        let from = y / STEP * columns;
        let cells = products[from..].iter_mut().zip(&mut sums[from..]);
        for (((product, sum), a), b) in cells.zip(a.as_chunks::<STEP>().0).zip(b.as_chunks::<STEP>().0) {
            let (mut both, mut one) = ([0i32; 8], 0i32);
            for i in 0..8 {
                both[i] = i32::from(a[2 * i]) * i32::from(b[2 * i]) + i32::from(a[2 * i + 1]) * i32::from(b[2 * i + 1]);
            }
            for a in a {
                one += i32::from(*a);
            }
            *product += both.map(|v| v as f32).iter().sum::<f32>();
            *sum += one as f32;
        }
    }
    out
}
}

fn blocks(sums: &[f32], width: usize) -> Blocks {
    let columns = width / STEP;
    let rows = sums.len() / columns.max(1);
    let (c, r) = (columns.saturating_sub(1), rows.saturating_sub(1));
    let values = (0..c * r)
        .map(|i| {
            let at = i / c * columns + i % c;
            (sums[at] + sums[at + 1] + sums[at + columns] + sums[at + columns + 1])
                / (BLOCK * BLOCK) as f32
        })
        .collect();
    Blocks {
        values,
        columns: c,
        rows: r,
    }
}

simd! {
pub fn mean(plane: &[i16], width: usize) -> Blocks {
    let (columns, rows) = (width / STEP, plane.len() / width / STEP);
    let mut sums = vec![0f32; columns * rows];
    for (y, line) in plane.chunks_exact(width).take(rows * STEP).enumerate() {
        for (sum, cell) in sums[y / STEP * columns..].iter_mut().zip(line.as_chunks::<STEP>().0) {
            *sum += cell.iter().map(|&v| i32::from(v)).sum::<i32>() as f32;
        }
    }
    blocks(&sums, width)
}
}

pub fn covariance(a: &[i16], b: &[i16], width: usize) -> Vec<f32> {
    let [products, a_sums] = cells(a, b, width);
    let [_, b_sums] = cells(b, b, width);
    let mut out = blocks(&products, width).values;
    let means = [a_sums, b_sums].map(|sums| blocks(&sums, width).values);
    for ((v, a), b) in out.iter_mut().zip(&means[0]).zip(&means[1]) {
        *v -= a * b;
    }
    out
}

pub fn texture_variance(fine: &[i16], width: usize) -> Blocks {
    let [products, sums] = cells(fine, fine, width);
    let mut out = blocks(&products, width);
    for (v, mean) in out.values.iter_mut().zip(blocks(&sums, width).values) {
        *v -= mean * mean;
    }
    out
}
