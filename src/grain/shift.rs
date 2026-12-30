use super::simd::simd;
use super::spectrum::{BLOCK, Spectrum};
use rustfft::num_complex::Complex;

/// A block with a pixel around it for its gradient, in lines as long as whole vectors.
const FRAMED: usize = BLOCK + 2;
const LINE: usize = FRAMED.next_multiple_of(8);
const TAPS: usize = 8;
const BEFORE: usize = TAPS / 2 - 1;
/// Rows at the edge of a band whose texture misses what lies beyond.
const EDGE: usize = 6;
/// Ways a block moves: down, right, and both changing across it, as in zooms and turns.
const WAYS: usize = 6;
const LANES: usize = 8;

const ROWS: usize = FRAMED + TAPS - 1;
const COLUMNS: usize = LINE + TAPS;

type Loaded = [[f32; COLUMNS]; ROWS];
type Framed = [[f32; LINE]; FRAMED];
type Lines = [[f32; BLOCK]; BLOCK];

/// Fine texture of a plane, with rows `above` the ones that are compared.
#[derive(Clone, Copy)]
pub struct Texture<'a> {
    pub values: &'a [i16],
    pub width: usize,
    pub above: usize,
}

/// Weights that read a line `by` pixels further on, by at most half a pixel.
fn further_on(by: f32) -> [f32; TAPS] {
    use std::f32::consts::PI;
    let weights: [f32; TAPS] = std::array::from_fn(|i| {
        let x = PI * (i as f32 - BEFORE as f32 - by);
        let fade = (x / (TAPS + 1) as f32).cos().powi(2);
        if x.abs() < 1e-3 {
            1.0
        } else {
            x.sin() / x * fade
        }
    });
    let sum: f32 = weights.iter().sum();
    weights.map(|w| w / sum)
}

simd! {
/// The block at a corner and enough pixels around it to read it moved.
fn load(texture: &Texture, corner: (i32, i32)) -> Loaded {
    let width = texture.width;
    let height = (texture.values.len() / width) as i32;
    let top = corner.0 - 1 - BEFORE as i32;
    let left = corner.1 - 1 - BEFORE as i32;
    let inside = left >= 0 && left as usize + COLUMNS <= width;
    let mut out = [[0f32; COLUMNS]; ROWS];
    for (i, out) in out.iter_mut().enumerate() {
        let row = (top + i as i32).clamp(0, height - 1) as usize;
        let row = &texture.values[row * width..][..width];
        if inside {
            let row = row[left as usize..][..COLUMNS].as_chunks::<LANES>().0;
            for (out, row) in out.as_chunks_mut::<LANES>().0.iter_mut().zip(row) {
                *out = row.map(f32::from);
            }
        } else {
            for (x, v) in out.iter_mut().enumerate() {
                *v = f32::from(row[(left + x as i32).clamp(0, width as i32 - 1) as usize]);
            }
        }
    }
    out
}
}

simd! {
/// The block and the pixels next to it, `by` pixels further down and right.
fn moved(loaded: &Loaded, by: (f32, f32)) -> Framed {
    let mut out = [[0f32; LINE]; FRAMED];
    if by == (0.0, 0.0) {
        for (out, line) in out.iter_mut().zip(&loaded[BEFORE..]) {
            *out = *line[BEFORE..].first_chunk().unwrap();
        }
        return out;
    }
    let (down, right) = (further_on(by.0), further_on(by.1));
    let mut lines = [[0f32; LINE]; ROWS];
    for (line, values) in lines.iter_mut().zip(loaded) {
        for (first, line) in line.as_chunks_mut::<LANES>().0.iter_mut().enumerate() {
            let mut sums = [0f32; LANES];
            for (k, weight) in right.iter().enumerate() {
                let values: &[f32; LANES] = values[first * LANES + k..].first_chunk().unwrap();
                for x in 0..LANES {
                    sums[x] += values[x] * weight;
                }
            }
            *line = sums;
        }
    }
    for (y, out) in out.iter_mut().enumerate() {
        let lines: &[[f32; LINE]; TAPS] = lines[y..].first_chunk().unwrap();
        for (i, out) in out.as_chunks_mut::<LANES>().0.iter_mut().enumerate() {
            let mut sums = [0f32; LANES];
            for (line, weight) in lines.iter().zip(down) {
                let line = &line.as_chunks::<LANES>().0[i];
                for x in 0..LANES {
                    sums[x] += line[x] * weight;
                }
            }
            *out = sums;
        }
    }
    out
}
}

/// Two blocks as their difference and what it gains when they move apart by a pixel.
struct Apart {
    difference: Lines,
    down: Lines,
    right: Lines,
}

simd! {
fn apart(now: &Framed, before: &Framed) -> Apart {
    let mut out = Apart { difference: [[0.0; BLOCK]; BLOCK], down: [[0.0; BLOCK]; BLOCK], right: [[0.0; BLOCK]; BLOCK] };
    let line = |rows: &Framed, y: usize, x: usize| -> [f32; BLOCK] { *rows[y][x..].first_chunk().unwrap() };
    for y in 0..BLOCK {
        let [a, b] = [now, before].map(|rows| line(rows, y + 1, 1));
        let [a_up, b_up] = [now, before].map(|rows| line(rows, y, 1));
        let [a_down, b_down] = [now, before].map(|rows| line(rows, y + 2, 1));
        let [a_left, b_left] = [now, before].map(|rows| line(rows, y + 1, 0));
        let [a_right, b_right] = [now, before].map(|rows| line(rows, y + 1, 2));
        for x in 0..BLOCK {
            out.difference[y][x] = a[x] - b[x];
            out.down[y][x] = (a_up[x] + b_up[x] - a_down[x] - b_down[x]) / 4.0;
            out.right[y][x] = (a_left[x] + b_left[x] - a_right[x] - b_right[x]) / 4.0;
        }
    }
    out
}
}

simd! {
/// Products of down, right and the difference with each other, all without their mean.
fn products(blocks: &Apart, rows: &std::ops::Range<usize>) -> [[f32; 3]; 3] {
    let lines = |part: &Lines| -> Lines { std::array::from_fn(|y| if rows.contains(&y) { part[y] } else { [0.0; BLOCK] }) };
    let parts = [lines(&blocks.down), lines(&blocks.right), lines(&blocks.difference)];
    let count = (rows.len() * BLOCK) as f32;
    let sums = parts.each_ref().map(sum);
    std::array::from_fn(|i| {
        std::array::from_fn(|j| dot(&parts[i.min(j)], &parts[i.max(j)]) - sums[i] * sums[j] / count)
    })
}
}

simd! {
fn sum(values: &Lines) -> f32 {
    let mut sums = [0f32; BLOCK];
    for line in values {
        for x in 0..BLOCK {
            sums[x] += line[x];
        }
    }
    sums.iter().sum()
}
}

simd! {
fn dot(a: &Lines, b: &Lines) -> f32 {
    let mut sums = [0f32; BLOCK];
    for (a, b) in a.iter().zip(b) {
        for x in 0..BLOCK {
            sums[x] += a[x] * b[x];
        }
    }
    sums.iter().sum()
}
}

/// Least squares: how much of each way explains the difference, from their products with each other and with it.
fn solve<const N: usize, const M: usize>(products: [[f32; M]; N]) -> [f32; N] {
    let mut rows = products.map(|row| row.map(f64::from));
    for (i, row) in rows.iter_mut().enumerate() {
        row[i] = row[i] * 1.0001 + 1e-3;
    }
    for i in 0..N {
        let lead = rows[i];
        for row in &mut rows[i + 1..] {
            let factor = row[i] / lead[i];
            for (v, l) in row.iter_mut().zip(lead) {
                *v -= factor * l;
            }
        }
    }
    let mut out = [0f64; N];
    for i in (0..N).rev() {
        let known: f64 = (i + 1..N).map(|j| rows[i][j] * out[j]).sum();
        out[i] = (rows[i][N] - known) / rows[i][i];
    }
    out.map(|v| v as f32)
}

/// Where rows and columns lie in the block, from -1 to 1, to the powers of 0 to 2.
const PLACES: [[f32; BLOCK]; 3] = {
    let mut out = [[1.0; BLOCK]; 3];
    let mut i = 0;
    while i < BLOCK {
        let place = (i as f32 + 0.5) / (BLOCK / 2) as f32 - 1.0;
        out[1][i] = place;
        out[2][i] = place * place;
        i += 1;
    }
    out
};

simd! {
/// Products of the ways with each other and with the difference, all without their mean.
fn way_products(blocks: &Apart, rows: &std::ops::Range<usize>) -> [[f32; WAYS + 1]; WAYS] {
    let count = (rows.len() * BLOCK) as f32;
    let mut squares = [[[0f32; BLOCK]; 3]; 3];
    let mut others = [[[0f32; BLOCK]; 2]; 2];
    let mut sums = [[[0f32; BLOCK]; 2]; 2];
    let mut differences = [0f32; BLOCK];
    for y in rows.clone() {
        let far = PLACES[1][y];
        let (down, right, difference) = (&blocks.down[y], &blocks.right[y], &blocks.difference[y]);
        for (sums, (a, b)) in squares.iter_mut().zip([(down, down), (down, right), (right, right)]) {
            let [plain, once, twice] = sums;
            for x in 0..BLOCK {
                let value = a[x] * b[x];
                plain[x] += value;
                once[x] += value * far;
                twice[x] += value * far * far;
            }
        }
        for x in 0..BLOCK {
            differences[x] += difference[x];
        }
        for ((others, sums), way) in others.iter_mut().zip(&mut sums).zip([down, right]) {
            let ([other, other_once], [sum, sum_once]) = (others, sums);
            for x in 0..BLOCK {
                let value = way[x] * difference[x];
                other[x] += value;
                other_once[x] += value * far;
                sum[x] += way[x];
                sum_once[x] += way[x] * far;
            }
        }
    }
    let total = |values: &[f32; BLOCK], power: usize| -> f32 {
        let mut out = [0f32; LANES];
        let (values, places) = (values.as_chunks::<LANES>().0, PLACES[power].as_chunks::<LANES>().0);
        for (values, places) in values.iter().zip(places) {
            for x in 0..LANES {
                out[x] += values[x] * places[x];
            }
        }
        out.iter().sum()
    };
    const KINDS: [(usize, usize, usize); WAYS] =
        [(0, 0, 0), (1, 0, 0), (0, 1, 0), (0, 0, 1), (1, 1, 0), (1, 0, 1)];
    let means = KINDS.map(|(plane, row, column)| total(&sums[plane][row], column) / count);
    let mean = differences.iter().sum::<f32>() / count;
    let mut out = [[0f32; WAYS + 1]; WAYS];
    for (i, (plane, row, column)) in KINDS.into_iter().enumerate() {
        for (j, (other, other_row, other_column)) in KINDS.into_iter().enumerate().skip(i) {
            let both = total(&squares[plane + other][row + other_row], column + other_column)
                - means[i] * means[j] * count;
            (out[i][j], out[j][i]) = (both, both);
        }
        out[i][WAYS] = total(&others[plane][row], column) - means[i] * mean * count;
    }
    out
}
}

simd! {
/// Takes shares of the ways away from the difference, all without their mean.
fn without(blocks: &mut Apart, rows: &std::ops::Range<usize>, shares: &[f32; WAYS]) {
    let mut sums = [0f32; BLOCK];
    for y in rows.clone() {
        let far = PLACES[1][y];
        let (down, right) = (&blocks.down[y], &blocks.right[y]);
        let line = &mut blocks.difference[y];
        for x in 0..BLOCK {
            let across = PLACES[1][x];
            line[x] -= down[x] * (shares[0] + shares[2] * far + shares[3] * across)
                + right[x] * (shares[1] + shares[4] * far + shares[5] * across);
            sums[x] += line[x];
        }
    }
    let mean = sums.iter().sum::<f32>() / (rows.len() * BLOCK) as f32;
    for (y, line) in blocks.difference.iter_mut().enumerate() {
        if rows.contains(&y) {
            for v in line {
                *v -= mean;
            }
        } else {
            *line = [0.0; BLOCK];
        }
    }
}
}

/// Half the variance between two blocks of source and encode, each moved half the way by parts of a pixel from `at`, or `None` where that explains nothing.
pub fn between_pixels(
    [now, encode]: [Texture; 2],
    [before, encode_before]: [Texture; 2],
    corner: (usize, usize),
    at: (i32, i32),
    spectrum: &Spectrum,
    scratch: &mut Vec<Complex<f32>>,
) -> Option<(f32, f32)> {
    const ROUNDS: usize = 4;
    const SETTLED: f32 = 0.15;
    let height = now.values.len() / now.width;
    let first = EDGE.saturating_sub(corner.0);
    let last = BLOCK - (corner.0 + BLOCK + EDGE).saturating_sub(height).min(EDGE);
    let rows = first..last;
    let here = (corner.0 as i32, corner.1 as i32);
    let there = (here.0 + before.above as i32 - at.0, here.1 - at.1);
    let halves = |[now, before]: &[Loaded; 2], by: (f32, f32)| {
        let half = (by.0 / 2.0, by.1 / 2.0);
        apart(&moved(now, half), &moved(before, (-half.0, -half.1)))
    };
    let source = [load(&now, here), load(&before, there)];
    let mut by = (0f32, 0f32);
    let mut blocks = halves(&source, by);
    for round in 0..ROUNDS {
        let [down, right, difference] = products(&blocks, &rows);
        let step = solve([down, right]);
        if round == 0 {
            let explained = step[0] * difference[0] + step[1] * difference[1];
            if explained < 0.02 * difference[2] {
                return None;
            }
        }
        if step[0].abs().max(step[1].abs()) < SETTLED {
            break;
        }
        by = (by.0 + step[0], by.1 + step[1]);
        if by.0.abs().max(by.1.abs()) > 1.0 {
            return None;
        }
        blocks = halves(&source, by);
    }
    let mut encodes = halves(&[load(&encode, here), load(&encode_before, there)], by);
    let shares = solve(way_products(&blocks, &rows));
    without(&mut blocks, &rows, &shares);
    without(&mut encodes, &rows, &shares);
    let left = [&blocks.difference, &encodes.difference];
    let between = |by: f32| (by - by.round()).abs() > 0.05;
    let kept = if between(by.0) || between(by.1) {
        spectrum.without_aliasing(left.map(|l| l.as_flattened()), scratch)
    } else {
        [1.0; 2]
    };
    let count = (rows.len() * BLOCK) as f32;
    let [source, encode] = [0, 1].map(|i| dot(left[i], left[i]) / count * kept[i] / 2.0);
    Some((source, encode))
}
