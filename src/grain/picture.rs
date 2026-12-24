use super::simd::simd;
use super::spectrum::BLOCK;

/// Texture blocks overlap by half.
pub const STEP: usize = BLOCK / 2;

const REACH: usize = 6;
const KERNEL: [f32; REACH + 1] = [
    0.199_675_63,
    0.176_213_12,
    0.121_109_39,
    0.064_825_19,
    0.027_023_16,
    0.008_773_13,
    0.002_218_20,
];

simd! {
/// Weighted sum of a line and those at equal distances around it.
fn weigh(lines: &[&[f32]; 2 * REACH + 1], out: &mut [f32]) {
    let (out, rest) = out.as_chunks_mut::<8>();
    let at = 8 * out.len();
    for (i, out) in out.iter_mut().enumerate() {
        let part = |line: usize| -> &[f32; 8] { lines[line][8 * i..].first_chunk().expect("lines as long as the output") };
        let mut sum = part(REACH).map(|v| v * KERNEL[0]);
        for d in 1..=REACH {
            let (a, b) = (part(REACH - d), part(REACH + d));
            for x in 0..8 {
                sum[x] += (a[x] + b[x]) * KERNEL[d];
            }
        }
        *out = sum;
    }
    for (x, out) in rest.iter_mut().enumerate() {
        let x = at + x;
        *out = lines[REACH][x] * KERNEL[0];
        for d in 1..=REACH {
            *out += (lines[REACH - d][x] + lines[REACH + d][x]) * KERNEL[d];
        }
    }
}
}

fn mirror(i: isize, n: usize) -> usize {
    let last = n as isize - 1;
    let i = i.abs();
    (if i > last { 2 * last - i } else { i }).clamp(0, last) as usize
}

/// Fine texture of a plane: what a Gaussian blur with sigma 2 and mirrored edges takes away.
pub fn fine(plane: &[f32], width: usize, height: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(plane.len());
    let mut padded = vec![0f32; width + 2 * REACH];
    let mut soft = vec![0f32; width];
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
        out.extend(rows[REACH].iter().zip(&soft).map(|(p, s)| p - s));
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
/// Sums of a, b and a * b over cells of STEP by STEP pixels.
fn cells(a: &[f32], b: &[f32], width: usize, height: usize) -> [Vec<f32>; 3] {
    let (columns, rows) = (width / STEP, height / STEP);
    let mut sums = [const { Vec::new() }; 3].map(|_: Vec<f32>| vec![0f32; columns * rows]);
    for (y, (a, b)) in a.chunks_exact(width).zip(b.chunks_exact(width)).take(rows * STEP).enumerate() {
        let from = y / STEP * columns;
        for (x, (a, b)) in a.as_chunks::<STEP>().0.iter().zip(b.as_chunks::<STEP>().0).enumerate() {
            let mut parts = [[0f32; 8]; 3];
            for i in 0..8 {
                parts[0][i] = a[i] + a[i + 8];
                parts[1][i] = b[i] + b[i + 8];
                parts[2][i] = a[i] * b[i] + a[i + 8] * b[i + 8];
            }
            for (sums, parts) in sums.iter_mut().zip(parts) {
                sums[from + x] += parts.iter().sum::<f32>();
            }
        }
    }
    sums
}
}

fn blocks(sums: &[f32], width: usize, height: usize) -> Blocks {
    let (columns, rows) = (width / STEP, height / STEP);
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

pub fn mean(plane: &[f32], width: usize, height: usize) -> Blocks {
    blocks(&cells(plane, plane, width, height)[0], width, height)
}

/// For textures, whose mean is zero but for what the block edges cut.
pub fn covariance(a: &[f32], b: &[f32], width: usize, height: usize) -> Blocks {
    let [ma, mb, mut out] = cells(a, b, width, height).map(|sums| blocks(&sums, width, height));
    for ((v, a), b) in out.values.iter_mut().zip(ma.values).zip(mb.values) {
        *v -= a * b;
    }
    out
}

pub fn texture_variance(fine: &[f32], width: usize, height: usize) -> Blocks {
    covariance(fine, fine, width, height)
}
