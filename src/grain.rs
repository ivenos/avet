mod fit;
mod gaussian;
mod measure;
mod outlook;
mod picture;
mod shift;
mod simd;
mod spectrum;
mod stream;
mod synth;

use anyhow::{Context, Result, bail};
use std::path::Path;

use crate::encode::{PipedReference, finish_feed};
use crate::target_quality::Cleanup;

pub const PREFIX: &str = "grain_";

pub struct Chunk<'a> {
    pub path: &'a Path,
    pub key: &'a str,
    /// Where the chunk starts in the video.
    pub first_frame: u64,
    pub work_dir: &'a Path,
    pub threads: usize,
    pub stem: &'a str,
}

/// The encoder's input.
pub enum Reference<'a> {
    File(&'a Path),
    /// Opened for the bit depth of the encode.
    Pipe(&'a dyn Fn(u8) -> Result<PipedReference>),
}

/// Adds the film grain a finished chunk lost as synthesis; returns the chunk's new size.
pub fn restore(chunk: &Chunk, reference: Reference) -> Result<u64> {
    let grained = chunk.work_dir.join(format!("{PREFIX}{}.ivf", chunk.key));
    let _cleanup = Cleanup(vec![grained.clone()]);

    let layout = stream::Layout::read(chunk.path)?;
    let (source, feeder) = match reference {
        Reference::File(path) => (measure::Source::File(path), None),
        Reference::Pipe(_) if layout.size_changes => (measure::Source::File(chunk.path), None),
        Reference::Pipe(open) => {
            let piped = open(layout.depth)?;
            (measure::Source::Raw(piped.ffmpeg), Some(piped.feeder))
        }
    };
    let measured = measure(chunk, source, &layout);
    if let Some(feeder) = feeder {
        finish_feed(feeder).context("read the source for its film grain")?;
    }
    let grain = match measured {
        Ok(grain) => grain,
        Err(e) if crate::job::is_transient(&e) => return Err(e),
        Err(e) => {
            tracing::warn!(
                "[{}] chunk {} gets no film grain, it could not be measured: {e:#}",
                chunk.stem,
                chunk.key
            );
            Vec::new()
        }
    };
    stream::write(chunk.path, &grained, &layout, &grain)
        .with_context(|| format!("write the film grain of chunk {}", chunk.key))?;
    let size = std::fs::metadata(&grained)
        .with_context(|| format!("read the size of {}", grained.display()))?
        .len();
    std::fs::rename(&grained, chunk.path)
        .with_context(|| format!("replace {}", chunk.path.display()))?;
    Ok(size)
}

/// The grain of every frame, in the order they are shown.
fn measure(
    chunk: &Chunk,
    source: measure::Source,
    layout: &stream::Layout,
) -> Result<Vec<fit::FrameGrain>> {
    if layout.size_changes {
        bail!("the encoder changes the picture size within it");
    }
    let features = measure::measure(measure::Inputs {
        source,
        encode: chunk.path,
        size: measure::Size {
            width: layout.width,
            height: layout.height,
            depth: layout.depth,
        },
        frames: layout.frames,
        threads: chunk.threads,
    })?;
    Ok(fit::fit(
        &features,
        layout.depth,
        chunk.threads,
        chunk.first_frame,
    ))
}

#[cfg(test)]
mod tests {
    use super::fit::{FrameGrain, PlaneGrain, filter_for, fit, followed, seed};
    use super::measure::{Picture, Size, measure_pictures};
    use super::outlook::Outlook;
    use super::spectrum::{Spectrum, misses};
    use super::stream::{Layout, write};
    use super::synth::{Filter, MANY_DRAWS, lay_out, look, luma_draws, template};
    use rabbit_av1::ivf::IvfReader;
    use rabbit_av1::{CodedGrain, ObuKind, StreamParser};

    const WIDTH: usize = 320;
    const HEIGHT: usize = 192;

    struct Random(u64);

    impl Random {
        fn normal(&mut self) -> f64 {
            let mut sum = -6.0;
            for _ in 0..12 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                sum += (self.0 >> 11) as f64 / (1u64 << 53) as f64;
            }
            sum
        }
    }

    /// A gray ramp between black bars, 10 bits, with noise of this deviation in luma and chroma. Every grain of luma is `size` pixels wide and high.
    fn picture(random: &mut Random, deviation: [f64; 2], size: usize) -> Picture {
        let mut bytes = Vec::new();
        let wide = WIDTH + size;
        let white: Vec<f64> = (0..wide * (HEIGHT + size))
            .map(|_| random.normal())
            .collect();
        let noise = |x: usize, y: usize| {
            let near = (0..size * size).map(|i| white[(y + i / size) * wide + x + i % size]);
            near.sum::<f64>() / size as f64
        };
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let value = if (32..HEIGHT - 32).contains(&y) {
                    300.0 + x as f64 + deviation[0] * noise(x, y)
                } else {
                    64.0
                };
                bytes.extend((value.round() as u16).to_le_bytes());
            }
        }
        for _ in 0..WIDTH * HEIGHT / 2 {
            let value = 512.0 + deviation[1] * random.normal();
            bytes.extend((value.round() as u16).to_le_bytes());
        }
        Picture(bytes)
    }

    fn grain_for(deviation: [f64; 2], grain: usize) -> Vec<FrameGrain> {
        let mut random = Random(9);
        fitted(
            (0..3)
                .map(|_| picture(&mut random, deviation, grain))
                .collect(),
            &clean(),
        )
    }

    fn clean() -> Picture {
        picture(&mut Random(1), [0.0; 2], 1)
    }

    /// The bars show the rows next to them.
    fn without_bars(mut one: Picture) -> Picture {
        const BAR: usize = 2 * WIDTH * 32;
        one.0.copy_within(BAR..2 * BAR, 0);
        let end = 2 * WIDTH * HEIGHT;
        one.0.copy_within(end - 2 * BAR..end - BAR, end - BAR);
        one
    }

    /// The noise of both pictures in one.
    fn both(a: &Picture, b: &Picture) -> Picture {
        let clean = clean();
        let [a, b, clean] = [a, b, &clean].map(|p| p.0.as_chunks::<2>().0);
        let sum = a.iter().zip(b).zip(clean).flat_map(|((a, b), c)| {
            let [a, b, c] = [a, b, c].map(|v| u16::from_le_bytes(*v));
            (a + b - c).to_le_bytes()
        });
        Picture(sum.collect())
    }

    fn fitted(sources: Vec<Picture>, encode: &Picture) -> Vec<FrameGrain> {
        let encodes = sources.iter().map(|_| Picture(encode.0.clone())).collect();
        fitted_to(sources, encodes)
    }

    fn fitted_to(sources: Vec<Picture>, encodes: Vec<Picture>) -> Vec<FrameGrain> {
        let size = Size {
            width: WIDTH,
            height: HEIGHT,
            depth: 10,
        };
        fit(&measure_pictures(sources, encodes, size), 10, 2, 0)
    }

    /// Deviation of the grain a decoder adds where luma has this 8-bit value.
    fn added(grain: &FrameGrain, plane: usize, luma: u8) -> f64 {
        let points = &grain.planes[plane].points;
        let Some(after) = points.iter().position(|p| p[0] >= luma) else {
            return points
                .last()
                .map_or(0.0, |p| scaled(grain, plane, f64::from(p[1])));
        };
        let [x1, y1] = points[after].map(f64::from);
        let [x0, y0] = points[after.saturating_sub(1)].map(f64::from);
        let t = if x1 > x0 {
            (f64::from(luma) - x0) / (x1 - x0)
        } else {
            0.0
        };
        scaled(grain, plane, y0 + (y1 - y0) * t)
    }

    fn scaled(grain: &FrameGrain, plane: usize, value: f64) -> f64 {
        let luma = template(&grain.planes[0].filter, grain.seed, 0, None, 10);
        let drawn = match plane {
            0 => luma,
            _ => template(
                &grain.planes[plane].filter,
                grain.seed,
                plane,
                Some(&luma),
                10,
            ),
        };
        let power =
            drawn.grain.iter().map(|&g| f64::from(g * g)).sum::<f64>() / drawn.grain.len() as f64;
        value * power.sqrt() / f64::from(1 << grain.scaling_shift)
    }

    #[test]
    fn lost_noise_comes_back_at_its_strength() {
        for grain in grain_for([9.0, 5.0], 1) {
            for luma in [90, 120, 140] {
                let is = added(&grain, 0, luma);
                assert!((8.0..10.0).contains(&is), "luma grain {is} at {luma}");
            }
            for plane in [1, 2] {
                let is = added(&grain, plane, 120);
                assert!(
                    (4.3..5.7).contains(&is),
                    "chroma grain {is} in plane {plane}"
                );
            }
        }
    }

    #[test]
    fn weak_grain_keeps_its_strength_when_a_decoder_rounds_it() {
        for deviation in [0.35, 0.4] {
            let mut random = Random(9);
            let sources: Vec<Picture> = (0..8)
                .map(|_| picture(&mut random, [deviation, 0.0], 2))
                .collect();
            let clean = clean();
            let [source, plain] = [&sources[0], &clean].map(|p| p.0.as_chunks::<2>().0);
            let lost = source[..WIDTH * HEIGHT]
                .iter()
                .zip(plain)
                .map(|(a, b)| {
                    let [a, b] = [a, b].map(|v| f64::from(u16::from_le_bytes(*v)));
                    (a - b).powi(2)
                })
                .sum::<f64>()
                / (WIDTH * (HEIGHT - 64)) as f64;
            for grain in fitted(sources, &clean) {
                let PlaneGrain { filter, points } = &grain.planes[0];
                let drawn = template(filter, grain.seed, 0, None, 10).grain;
                let value = points.get(points.len() / 2).map_or(0, |p| i32::from(p[1]));
                let half = 1 << (grain.scaling_shift - 1);
                let rounded = drawn
                    .iter()
                    .map(|g| f64::from((g * value + half) >> grain.scaling_shift).powi(2));
                let is = rounded.sum::<f64>() / drawn.len() as f64;
                assert!(
                    (0.75..1.25).contains(&(is / lost)),
                    "variance {is} instead of {lost}"
                );
            }
        }
    }

    #[test]
    fn grain_the_source_repeats_comes_back_weaker() {
        let half = [9.0 * 0.5f64.sqrt(), 0.0];
        let still = picture(&mut Random(5), half, 1);
        let mut random = Random(9);
        let sources = (0..3).map(|_| both(&still, &picture(&mut random, half, 1)));
        for grain in fitted(sources.collect(), &clean()) {
            for luma in [90, 120, 140] {
                let is = added(&grain, 0, luma);
                assert!((6.9..8.4).contains(&is), "luma grain {is} at {luma}");
            }
        }
    }

    #[test]
    fn grain_the_source_repeats_comes_back_weaker_when_few_blocks_are_compared() {
        let half = [9.0 * 0.5f64.sqrt(), 0.0];
        let still = picture(&mut Random(5), half, 1);
        let mut random = Random(9);
        let sources = (0..3).map(|_| both(&still, &picture(&mut random, half, 1)));
        let encodes = (0..3).map(|_| clean()).collect();
        let size = Size {
            width: WIDTH,
            height: HEIGHT,
            depth: 10,
        };
        let mut measured = measure_pictures(sources.collect(), encodes, size);
        for compared in measured.iter_mut().filter_map(|f| f[0].unrepeated.as_mut()) {
            for (i, left) in compared.source.iter_mut().enumerate() {
                if i % 4 != 0 {
                    *left = f32::NAN;
                    compared.encode[i] = f32::NAN;
                }
            }
        }
        for grain in fit(&measured, 10, 1, 0) {
            for luma in [90, 120, 140] {
                let is = added(&grain, 0, luma);
                assert!((6.9..8.4).contains(&is), "luma grain {is} at {luma}");
            }
        }
    }

    #[test]
    fn grain_of_frames_shown_more_than_once_comes_back_at_its_strength() {
        for shown in [&[2, 1, 1, 1, 2, 1, 1, 1][..], &[3, 2, 3, 2]] {
            let mut random = Random(9);
            let sources = shown.iter().flat_map(|&times| {
                let one = picture(&mut random, [9.0, 5.0], 1);
                (0..times).map(move |_| Picture(one.0.clone()))
            });
            for grain in fitted(sources.collect(), &clean()) {
                for luma in [90, 120, 140] {
                    let is = added(&grain, 0, luma);
                    assert!((8.0..10.0).contains(&is), "luma grain {is} at {luma}");
                }
                let is = added(&grain, 1, 120);
                assert!((4.3..5.7).contains(&is), "chroma grain {is}");
            }
        }
    }

    #[test]
    fn a_frame_shown_again_keeps_its_grain() {
        let shown = [2, 1, 1, 1, 2, 1, 1, 1];
        let mut random = Random(9);
        let sources = shown.iter().flat_map(|&times| {
            let one = picture(&mut random, [9.0, 5.0], 1);
            (0..times).map(move |_| Picture(one.0.clone()))
        });
        let grain = fitted(sources.collect(), &clean());
        let again: Vec<usize> = (1..grain.len())
            .filter(|&i| grain[i].seed == grain[i - 1].seed)
            .collect();
        assert_eq!(again, [1, 6]);
    }

    #[test]
    fn chunks_of_the_same_picture_get_different_grain() {
        let size = Size {
            width: WIDTH,
            height: HEIGHT,
            depth: 10,
        };
        let source = || vec![picture(&mut Random(9), [9.0, 5.0], 1)];
        let measured = measure_pictures(source(), vec![clean()], size);
        let [first, later] = [0, 240].map(|frame| fit(&measured, 10, 1, frame).swap_remove(0));
        assert_ne!(first.seed, later.seed);
    }

    #[test]
    fn frames_between_fast_cuts_are_not_taken_for_repeated_ones() {
        let mut random = Random(9);
        let sources = [0u16, 1, 1, 2, 3, 3, 4, 5].map(|shot| {
            let mut one = picture(&mut random, [9.0, 0.0], 1);
            for value in &mut one.0.as_chunks_mut::<2>().0[..WIDTH * HEIGHT] {
                *value = (u16::from_le_bytes(*value) + 100 * (shot % 3)).to_le_bytes();
            }
            one
        });
        let grain = fitted(sources.into(), &clean());
        for (frame, two) in grain.windows(2).enumerate() {
            assert_ne!(two[0].seed, two[1].seed, "after frame {frame}");
        }
    }

    #[test]
    fn held_drawings_with_new_grain_are_not_taken_for_repeated_frames() {
        let mut detail = picture(&mut Random(5), [30.0, 0.0], 1);
        let plain = clean();
        for (i, value) in detail.0.as_chunks_mut::<2>().0[..WIDTH * HEIGHT]
            .iter_mut()
            .enumerate()
        {
            if i % WIDTH < WIDTH / 2 {
                *value = plain.0.as_chunks().0[i];
            }
        }
        let mut random = Random(9);
        let sources = [0u16, 0, 1, 1, 2, 2, 0, 0, 1, 1].map(|drawing| {
            let mut one = both(&detail, &picture(&mut random, [3.0, 0.0], 1));
            for value in &mut one.0.as_chunks_mut::<2>().0[..WIDTH * HEIGHT] {
                *value = (u16::from_le_bytes(*value) + 100 * drawing).to_le_bytes();
            }
            one
        });
        let grain = fitted(sources.into(), &detail);
        for (frame, two) in grain.windows(2).enumerate() {
            assert_ne!(two[0].seed, two[1].seed, "after frame {frame}");
        }
    }

    #[test]
    fn grain_on_detail_comes_back_where_the_source_repeats_a_part() {
        let detail = picture(&mut Random(5), [30.0, 0.0], 1);
        let repeated = picture(&mut Random(6), [3.0, 0.0], 1);
        let mut random = Random(9);
        let sources = (0..3).map(|_| {
            let mut grain = picture(&mut random, [3.0, 0.0], 1);
            let part = 2 * WIDTH * 112..2 * WIDTH * HEIGHT;
            grain.0[part.clone()].copy_from_slice(&repeated.0[part]);
            both(&detail, &grain)
        });
        for grain in fitted(sources.collect(), &detail) {
            for luma in [90, 120, 140] {
                let is = added(&grain, 0, luma);
                assert!((2.0..4.0).contains(&is), "luma grain {is} at {luma}");
            }
        }
    }

    #[test]
    fn lines_that_change_beside_clean_areas_get_no_grain() {
        let lines = |contrast: u16| {
            let mut picture = clean();
            let luma = picture.0.as_chunks_mut::<2>().0[..WIDTH * HEIGHT].iter_mut();
            for (i, value) in luma.enumerate() {
                let (x, y) = (i % WIDTH, i / WIDTH);
                if x >= 280 && (32..HEIGHT - 32).contains(&y) && x / 2 % 2 == 0 {
                    *value = (300 + x as u16 + contrast).to_le_bytes();
                }
            }
            picture
        };
        let sources = [80, 92, 80].map(lines);
        for grain in fitted(sources.into(), &lines(80)) {
            for luma in [90, 120, 140] {
                let is = added(&grain, 0, luma);
                assert!(is < 1.0, "luma grain {is} at {luma}");
            }
        }
    }

    /// A picture with detail of this contrast, `moved` pixels further down and right, and luma noise of this deviation.
    fn detail(random: &mut Random, moved: f64, contrast: f64, noise: f64) -> Picture {
        let mut waves = Random(7);
        let waves: Vec<[f64; 4]> = (0..40)
            .map(|_| [1.0, 1.0, 9.0, 2.0].map(|most| most * waves.normal()))
            .collect();
        let mut out = clean();
        let luma = out.0.as_chunks_mut::<2>().0[..WIDTH * HEIGHT].iter_mut();
        for (i, value) in luma.enumerate() {
            let (x, y) = (i % WIDTH, i / WIDTH);
            if (32..HEIGHT - 32).contains(&y) {
                let (x, y) = (x as f64 - moved, y as f64 - moved);
                let wave = |[down, right, height, start]: &[f64; 4]| {
                    height * (y * down.clamp(-1.0, 1.0) + x * right.clamp(-1.0, 1.0) + start).sin()
                };
                let bright =
                    300.0 + (i % WIDTH) as f64 + contrast * waves.iter().map(wave).sum::<f64>();
                let bright = bright + noise * random.normal();
                *value = (bright.round().max(0.0) as u16).to_le_bytes();
            }
        }
        out
    }

    #[test]
    fn detail_that_moves_by_parts_of_a_pixel_is_not_taken_for_grain() {
        for speed in [0.0, 0.25, 0.5, 1.5] {
            let mut random = Random(9);
            let mut pictures = |contrast, noise| {
                (0..4)
                    .map(|i| detail(&mut random, speed * f64::from(i), contrast, noise))
                    .collect::<Vec<_>>()
            };
            for grain in fitted_to(pictures(1.0, 4.0), pictures(0.8, 0.0)) {
                for luma in [90, 120, 140] {
                    let is = added(&grain, 0, luma);
                    assert!(
                        (3.4..6.5).contains(&is),
                        "luma grain {is} at {luma}, speed {speed}"
                    );
                }
            }
        }
    }

    #[test]
    fn motion_that_cannot_be_followed_leaves_the_grain_around_it_as_it_is() {
        let mut random = Random(9);
        let changing: Vec<Picture> = (0..4)
            .map(|seed| {
                let mut one = picture(&mut Random(20 + seed), [30.0, 0.0], 2);
                let plain = clean();
                for (i, value) in one.0.as_chunks_mut::<2>().0[..WIDTH * HEIGHT]
                    .iter_mut()
                    .enumerate()
                {
                    if !(110..210).contains(&(i % WIDTH)) {
                        *value = plain.0.as_chunks().0[i];
                    }
                }
                one
            })
            .collect();
        let sources = changing
            .iter()
            .map(|one| both(one, &picture(&mut random, [4.0, 0.0], 1)))
            .collect();
        for grain in fitted_to(sources, changing) {
            for luma in [85, 115, 145] {
                let is = added(&grain, 0, luma);
                assert!((3.2..7.0).contains(&is), "luma grain {is} at {luma}");
            }
        }
    }

    #[test]
    fn strong_grain_the_encode_keeps_in_part_is_not_taken_for_motion() {
        let mut random = Random(9);
        let beside = |inner: Picture, outer: &Picture| {
            let mut one = inner;
            for (i, value) in one.0.as_chunks_mut::<2>().0[..WIDTH * HEIGHT]
                .iter_mut()
                .enumerate()
            {
                if !(64..256).contains(&(i % WIDTH)) {
                    *value = outer.0.as_chunks().0[i];
                }
            }
            without_bars(one)
        };
        let detail = picture(&mut Random(5), [8.0, 0.0], 2);
        let mut pictures = |noise: [f64; 2]| -> Vec<Picture> {
            (0..4)
                .map(|_| {
                    let [strong, weak] = noise.map(|n| picture(&mut random, [n, 0.0], 1));
                    beside(strong, &both(&detail, &weak))
                })
                .collect()
        };
        for grain in fitted_to(pictures([12.0, 2.0]), pictures([6.0, 0.0])) {
            for luma in [105, 115, 125] {
                let is = added(&grain, 0, luma);
                assert!((8.5..13.0).contains(&is), "luma grain {is} at {luma}");
            }
        }
    }

    /// Pictures with grain of these deviations, the first in the upper 80 rows.
    fn halves([upper, lower]: [f64; 2]) -> Vec<Picture> {
        const UPPER: usize = 2 * WIDTH * 80;
        let mut random = Random(9);
        (0..4)
            .map(|_| {
                let [upper, mut one] =
                    [upper, lower].map(|n| without_bars(picture(&mut random, [n, 0.0], 1)));
                one.0[..UPPER].copy_from_slice(&upper.0[..UPPER]);
                one
            })
            .collect()
    }

    #[test]
    fn weaker_grain_in_the_smaller_half_does_not_set_the_strength() {
        for grain in fitted(halves([5.5, 10.0]), &without_bars(clean())) {
            for luma in [95, 115, 135] {
                let is = added(&grain, 0, luma);
                assert!((7.5..11.0).contains(&is), "luma grain {is} at {luma}");
            }
        }
    }

    #[test]
    fn clean_areas_stay_clean_beside_grain_at_the_same_luma() {
        for grain in fitted(halves([0.0, 10.0]), &without_bars(clean())) {
            for luma in [95, 115, 135] {
                let is = added(&grain, 0, luma);
                assert!(is < 3.0, "luma grain {is} at {luma}");
            }
        }
    }

    #[test]
    fn color_detail_that_cannot_be_followed_is_not_taken_for_grain() {
        const DETAILED: usize = 2 * (WIDTH * HEIGHT + WIDTH / 2 * 54);
        let mut random = Random(9);
        let mut pictures = |detail: f64, noise: f64| -> Vec<Picture> {
            (0..4)
                .map(|seed| {
                    let mut one = clean();
                    let detail = picture(&mut Random(20 + seed), [0.0, detail], 1);
                    one.0[..DETAILED].copy_from_slice(&detail.0[..DETAILED]);
                    both(&one, &picture(&mut random, [0.0, noise], 1))
                })
                .collect()
        };
        for grain in fitted_to(pictures(16.0, 4.0), pictures(10.0, 0.0)) {
            for luma in [90, 115, 140] {
                let is = added(&grain, 1, luma);
                assert!((3.0..9.0).contains(&is), "color grain {is} at {luma}");
            }
        }
    }

    #[test]
    fn frames_too_fast_to_follow_are_left_out_when_others_can_be_followed() {
        let left_out = |fast: std::ops::Range<u64>| -> Vec<u64> {
            let mut random = Random(9);
            let detail = |frame: u64| {
                let seed = if fast.contains(&frame) { frame } else { 5 };
                let one = picture(&mut Random(seed), [30.0, 0.0], 1);
                without_bars(one)
            };
            let sources: Vec<_> = (0..20)
                .map(|frame| both(&detail(frame), &picture(&mut random, [3.0, 0.0], 1)))
                .collect();
            let encodes = (0..20).map(detail).collect();
            let size = Size {
                width: WIDTH,
                height: HEIGHT,
                depth: 10,
            };
            let kept = followed(&measure_pictures(sources, encodes, size));
            (0..20).filter(|&f| !kept.contains(&(f as usize))).collect()
        };
        let out = left_out(15..18);
        assert!(
            !out.is_empty() && out.iter().all(|f| (15..=18).contains(f)),
            "{out:?}"
        );
        assert!(left_out(0..20).is_empty());
    }

    #[test]
    fn coarse_grain_stays_clear_of_the_decoders_limits() {
        for grain in grain_for([9.0, 5.0], 5) {
            let drawn = template(&grain.planes[0].filter, grain.seed, 0, None, 10).grain;
            let cut = drawn.iter().filter(|g| !(-511..511).contains(*g)).count();
            assert!(cut * 200 < drawn.len(), "{cut} of {} values", drawn.len());
        }
    }

    #[test]
    fn the_grain_moves_from_frame_to_frame() {
        let mut seen = std::collections::HashSet::new();
        for frame in 0..65_535 {
            let seed = seed(frame);
            assert_ne!(seed, 0, "no noise in frame {frame}");
            assert!(seen.insert(seed), "seed {seed} comes back in frame {frame}");
        }
    }

    #[test]
    fn black_bars_stay_clean() {
        for grain in grain_for([9.0, 0.0], 1) {
            assert_eq!(added(&grain, 0, 16), 0.0);
        }
    }

    #[test]
    fn bars_thinner_than_a_block_stay_clean() {
        const CUT: usize = 22;
        let trimmed = |picture: Picture| {
            let luma = 2 * WIDTH * CUT..2 * WIDTH * (HEIGHT - CUT);
            let chroma = 2 * WIDTH * HEIGHT + WIDTH * CUT / 2;
            let planes = [chroma, chroma + WIDTH * HEIGHT / 2]
                .map(|start| start..start + WIDTH * (HEIGHT - 2 * CUT) / 2);
            let kept = [
                &picture.0[luma],
                &picture.0[planes[0].clone()],
                &picture.0[planes[1].clone()],
            ];
            Picture(kept.concat())
        };
        let size = Size {
            width: WIDTH,
            height: HEIGHT - 2 * CUT,
            depth: 10,
        };
        let mut random = Random(9);
        let sources = (0..3).map(|_| trimmed(picture(&mut random, [9.0, 5.0], 1)));
        let encodes = (0..3).map(|_| trimmed(clean())).collect();
        for grain in fit(
            &measure_pictures(sources.collect(), encodes, size),
            10,
            2,
            0,
        ) {
            for plane in 0..3 {
                assert_eq!(added(&grain, plane, 16), 0.0, "plane {plane}");
            }
            let is = added(&grain, 0, 90);
            assert!((8.0..10.0).contains(&is), "luma grain {is}");
        }
    }

    #[test]
    fn black_edges_are_bars_on_every_side_and_at_every_depth() {
        const SIDE: usize = 64;
        let inside = 2..SIDE - 2;
        for depth in [8, 10] {
            let bars = |black: &dyn Fn(usize, usize) -> bool| {
                let mut bytes = Vec::new();
                let mut push = |value: u16| {
                    let value = value >> (10 - depth);
                    bytes.extend(&value.to_le_bytes()[..if depth > 8 { 2 } else { 1 }]);
                };
                for i in 0..SIDE * SIDE {
                    push(if black(i % SIDE, i / SIDE) { 64 } else { 120 });
                }
                (0..SIDE * SIDE / 2).for_each(|_| push(512));
                let size = Size {
                    width: SIDE,
                    height: SIDE,
                    depth,
                };
                let picture = || vec![Picture(bytes.clone())];
                measure_pictures(picture(), picture(), size)[0][0].bars
            };
            assert!(!bars(&|_, _| false), "a dark picture at {depth} bits");
            assert!(
                !bars(&|x, y| y < 2 && x > 0),
                "a broken bar at {depth} bits"
            );
            let edges: [&dyn Fn(usize, usize) -> bool; 4] = [
                &|_, y| y < inside.start,
                &|_, y| y >= inside.end,
                &|x, _| x < inside.start,
                &|x, _| x >= inside.end,
            ];
            for (edge, black) in edges.into_iter().enumerate() {
                assert!(bars(black), "edge {edge} at {depth} bits");
            }
        }
    }

    #[test]
    fn neighboring_blocks_of_grain_overlap_as_in_the_specification() {
        let luma = template(&Filter::default(), 7391, 0, None, 10);
        let chroma = template(&Filter::default(), 7391, 1, Some(&luma), 10);
        for (drawn, tile, margin, blend) in [
            (&luma, 32, 9, &[(27.0, 17.0), (17.0, 27.0)][..]),
            (&chroma, 16, 6, &[(23.0, 22.0)][..]),
        ] {
            let size = 2 * tile;
            let laid = lay_out(drawn, size, &mut || (0, 0));
            let laid = |x: usize, y: usize| f32::from(laid[y * size + x]) / 16.0;
            let at =
                |x: usize, y: usize| drawn.grain[(margin + y) * drawn.width + margin + x] as f32;
            for (i, (old, new)) in blend.iter().enumerate() {
                for along in blend.len()..tile {
                    let across = (old * at(tile + i, along) + new * at(i, along)) / 32.0;
                    assert!((laid(tile + i, along) - across).abs() < 0.04);
                    let down = (old * at(along, tile + i) + new * at(along, i)) / 32.0;
                    assert!((laid(along, tile + i) - down).abs() < 0.04);
                }
            }
        }
    }

    #[test]
    fn grain_worked_out_from_a_filter_looks_like_the_drawn_one() {
        let spectrum = Spectrum::new();
        let outlook = Outlook::new(&spectrum);
        let mut coarse = Filter {
            shift: 7,
            ..Filter::default()
        };
        (coarse.taps[17], coarse.taps[23]) = (40, 45);
        let chroma = Filter { luma: 60, ..coarse };
        let templates = luma_draws(&coarse, 10, MANY_DRAWS);
        let below = outlook.below(&coarse);
        let plain = outlook.look(&spectrum, &Filter::default(), None, 0);
        let noise = look(
            &spectrum,
            &Filter::default(),
            0,
            None,
            10,
            MANY_DRAWS,
            &mut vec![],
        );
        let unit = noise.deviation / plain.unwrap().deviation;
        for (plane, filter, templates, below) in [
            (0, coarse, None, None),
            (1, chroma, Some(&templates[..]), Some(&below[..])),
        ] {
            let worked_out = outlook.look(&spectrum, &filter, below, plane).unwrap();
            let drawn = look(
                &spectrum,
                &filter,
                plane,
                templates,
                10,
                MANY_DRAWS,
                &mut vec![],
            );
            for (band, (is, drawn)) in worked_out.pattern.iter().zip(drawn.pattern).enumerate() {
                assert!(
                    (is / drawn).ln().abs() < 0.25,
                    "plane {plane} band {band}: {is} {drawn}"
                );
            }
            let pairs = [
                (worked_out.deviation * unit, drawn.deviation),
                (worked_out.texture, drawn.texture),
                (
                    1.0 + worked_out.luma_correlation,
                    1.0 + drawn.luma_correlation,
                ),
            ];
            for (is, drawn) in pairs {
                assert!(
                    (is / drawn - 1.0).abs() < 0.05,
                    "plane {plane}: {is} {drawn}"
                );
            }
        }
    }

    #[test]
    fn coarse_color_grain_keeps_its_pattern_within_the_limits_of_the_filter() {
        let spectrum = Spectrum::new();
        let drawn =
            |filter: Filter| look(&spectrum, &filter, 1, None, 10, MANY_DRAWS, &mut vec![]).pattern;
        let mut coarse = Filter {
            shift: 6,
            ..Filter::default()
        };
        coarse.taps[8..11].copy_from_slice(&[-16, 45, -32]);
        coarse.taps[15..18].copy_from_slice(&[45, -125, 90]);
        coarse.taps[22..24].copy_from_slice(&[-32, 90]);
        let mut wanted = drawn(coarse).map(|p| p.powi(2));
        spectrum.normalize(&mut wanted);
        let is = drawn(filter_for(&spectrum, &wanted, 0.0, Some(7)));
        let off = misses(&is, &wanted, &spectrum.weights);
        assert!(off < 2.0, "{off}");
    }

    #[test]
    fn a_clean_encode_gets_no_grain() {
        for grain in grain_for([0.0, 0.0], 1) {
            assert!(
                grain.planes.iter().all(|p| p.points.is_empty()),
                "{grain:?}"
            );
        }
    }

    #[test]
    fn templates_follow_the_specification() {
        let filter = Filter {
            taps: std::array::from_fn(|i| ((i * 37 + 11) % 19) as i8 - 9),
            luma: 0,
            shift: 7,
            scale: 0,
        };
        let hash = |values: &[i32]| {
            values
                .iter()
                .fold(0u32, |h, &v| h.wrapping_mul(31).wrapping_add(v as u32))
        };
        let luma = template(&filter, 7391, 0, None, 10);
        let chroma = Filter { luma: 30, ..filter };
        let cb = template(&chroma, 7391, 1, Some(&luma), 10);
        let cr = template(&chroma, 7391, 2, Some(&luma), 8);
        let halved = Filter { scale: 1, ..filter };
        let halved = template(&halved, 7391, 0, None, 10);
        assert_eq!(
            [&luma, &cb, &cr, &halved].map(|t| hash(&t.grain)),
            [2097411360, 1259197766, 2226373504, 2591589418]
        );
    }

    #[test]
    fn every_frame_carries_its_own_grain() {
        let dir = tempfile::tempdir().unwrap();
        let (input, output) = (dir.path().join("in.ivf"), dir.path().join("out.ivf"));
        std::fs::write(&input, include_bytes!("grain/tests/hidden_frames.ivf")).unwrap();
        let layout = Layout::read(&input).unwrap();
        assert_eq!(
            (layout.width, layout.height, layout.depth, layout.frames),
            (64, 64, 10, 18)
        );
        let mut one = grain_for([9.0, 5.0], 1).swap_remove(0);
        for plane in &mut one.planes {
            (plane.filter.scale, plane.filter.shift) = (2, 8);
        }
        let mut grain: Vec<FrameGrain> = (0..18)
            .map(|i| FrameGrain {
                seed: 100 + i,
                ..one.clone()
            })
            .collect();
        grain[7] = FrameGrain::default();
        write(&input, &output, &layout, &grain).unwrap();

        let mut reader = IvfReader::new(std::fs::File::open(&output).unwrap()).unwrap();
        let mut parser = StreamParser::new();
        let mut slots: [Option<u16>; 8] = [None; 8];
        let mut shown = Vec::new();
        while let Some(packet) = reader.next_packet().unwrap() {
            for obu in parser.parse_packet(&packet.data).unwrap() {
                match obu.kind {
                    ObuKind::Sequence(sequence) => assert!(sequence.film_grain_params_present),
                    ObuKind::Frame(frame) if frame.header.show_existing_frame => {
                        shown.push(slots[frame.header.frame_to_show]);
                    }
                    ObuKind::Frame(frame) => {
                        let seed = match frame.grain {
                            CodedGrain::Full { seed, params } => {
                                assert_eq!(
                                    (params.grain_scale_shift, params.ar_coeff_shift),
                                    (2, 8)
                                );
                                assert!(params.overlap_flag);
                                Some(seed)
                            }
                            _ => None,
                        };
                        for (i, slot) in slots.iter_mut().enumerate() {
                            if frame.header.refresh_frame_flags >> i & 1 == 1 {
                                *slot = seed;
                            }
                        }
                        if frame.header.show_frame {
                            shown.push(seed);
                        }
                    }
                    _ => {}
                }
            }
        }
        let expected: Vec<Option<u16>> = (0..18).map(|i| (i != 7).then_some(100 + i)).collect();
        assert_eq!(shown, expected);
    }

    #[test]
    fn color_grain_without_luma_grain_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let (input, output) = (dir.path().join("in.ivf"), dir.path().join("out.ivf"));
        std::fs::write(&input, include_bytes!("grain/tests/hidden_frames.ivf")).unwrap();
        let layout = Layout::read(&input).unwrap();
        let mut one = grain_for([0.0, 5.0], 1).swap_remove(0);
        assert!(one.planes[0].points.is_empty());
        one.planes[2].points = vec![[100, 7], [200, 9]];
        write(&input, &output, &layout, &vec![one.clone(); 18]).unwrap();

        let mut reader = IvfReader::new(std::fs::File::open(&output).unwrap()).unwrap();
        let mut parser = StreamParser::new();
        let packet = reader.next_packet().unwrap().unwrap();
        let written = parser
            .parse_packet(&packet.data)
            .unwrap()
            .into_iter()
            .find_map(|obu| match obu.kind {
                ObuKind::Frame(frame) => match frame.grain {
                    CodedGrain::Full { params, .. } => Some(params),
                    _ => None,
                },
                _ => None,
            })
            .expect("film grain in the first frame");
        assert!(written.scaling_points_y.iter().all(|p| p[1] == 0));
        assert_eq!(written.scaling_points_cb, one.planes[1].points);
        assert_eq!(written.scaling_points_cr, one.planes[2].points);
        for (mult, luma_mult, offset) in [
            (written.cb_mult, written.cb_luma_mult, written.cb_offset),
            (written.cr_mult, written.cr_luma_mult, written.cr_offset),
        ] {
            for (luma, color) in [(40, 200), (180, 90)] {
                let mixed = luma * (i32::from(luma_mult) - 128) + color * (i32::from(mult) - 128);
                assert_eq!((mixed >> 6) + i32::from(offset) - 256, luma);
            }
        }
    }

    #[test]
    fn a_chunk_whose_picture_size_changes_is_kept_without_grain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("00001.ivf");
        std::fs::write(&path, include_bytes!("grain/tests/resized.ivf")).unwrap();
        let size = super::restore(
            &super::Chunk {
                path: &path,
                key: "00001",
                first_frame: 0,
                work_dir: dir.path(),
                threads: 1,
                stem: "film",
            },
            super::Reference::File(std::path::Path::new("unused.mkv")),
        )
        .unwrap();
        assert_eq!(size, std::fs::metadata(&path).unwrap().len());
        assert_eq!(crate::av1::ivf_frame_count(&path).unwrap(), 6);
    }
}
