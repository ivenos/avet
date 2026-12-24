use super::fit::{FrameGrain, fit, seeds};
use super::measure::{Picture, Size, measure_pictures};
use super::stream::{Layout, write};
use super::synth::{Filter, template};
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
    let size = Size {
        width: WIDTH,
        height: HEIGHT,
        depth: 10,
    };
    let encodes = sources.iter().map(|_| Picture(encode.0.clone())).collect();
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
    for frame in 0..10_000 {
        for seed in seeds(frame).take(6) {
            assert!(seen.insert(seed), "seed {seed} comes back in frame {frame}");
        }
    }
}

#[test]
fn black_bars_stay_clean() {
    for grain in grain_for([9.0, 0.0], 1) {
        assert_eq!(added(&grain, 0, 16), 0.0);
    }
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
    std::fs::write(&input, include_bytes!("tests/hidden_frames.ivf")).unwrap();
    let layout = Layout::read(&input).unwrap();
    assert_eq!(
        (layout.width, layout.height, layout.depth, layout.frames),
        (64, 64, 10, 18)
    );
    let mut one = grain_for([9.0, 5.0], 1).swap_remove(0);
    for plane in &mut one.planes {
        plane.filter.scale = 2;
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
                            assert_eq!(params.grain_scale_shift, 2);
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
fn a_chunk_whose_picture_size_changes_is_kept_without_grain() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("00001.ivf");
    std::fs::write(&path, include_bytes!("tests/resized.ivf")).unwrap();
    let size = super::restore(&super::Chunk {
        path: &path,
        key: "00001",
        reference: std::path::Path::new("unused.mkv"),
        first_frame: 0,
        work_dir: dir.path(),
        threads: 1,
        stem: "film",
    })
    .unwrap();
    assert_eq!(size, std::fs::metadata(&path).unwrap().len());
    assert_eq!(crate::av1::ivf_frame_count(&path).unwrap(), 6);
}
