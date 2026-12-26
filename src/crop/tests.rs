use super::*;

#[test]
fn a_letterbox_is_a_crop_and_a_lit_corner_of_a_dark_scene_is_not() {
    let crop = |w, h, x, y| Some(Crop { w, h, x, y });

    assert_eq!(
        classify(crop(1920, 800, 0, 140), 1920, 1080),
        (crop(1920, 800, 0, 140), true)
    );
    assert_eq!(
        classify(crop(1440, 1080, 240, 0), 1920, 1080),
        (crop(1440, 1080, 240, 0), true)
    );

    assert_eq!(
        classify(crop(640, 360, 100, 100), 1920, 1080),
        (None, false)
    );
    assert_eq!(
        classify(crop(640, 360, 640, 360), 1920, 1080),
        (None, false)
    );
    assert_eq!(classify(crop(1920, 1072, 0, 4), 1920, 1080), (None, true));
    assert_eq!(classify(None, 1920, 1080), (None, true));
}

#[test]
fn a_cache_that_cannot_be_read_is_not_read_as_no_black_bars() {
    let dir = tempfile::TempDir::new().unwrap();
    let cached = |path: &Path| {
        detect(
            Path::new("/nonexistent/film.mkv"),
            60.0,
            path,
            "film",
            (640, 360),
            None,
        )
    };

    let cache = dir.path().join("crop.cache");
    std::fs::write(&cache, "crop=640:276:0:42\n").unwrap();
    assert_eq!(
        cached(&cache).unwrap().as_deref(),
        Some("crop=640:276:0:42")
    );
    std::fs::write(&cache, "").unwrap();
    assert_eq!(cached(&cache).unwrap(), None);

    let unreadable = dir.path().join("as-a-dir");
    std::fs::create_dir(&unreadable).unwrap();
    assert!(
        cached(&unreadable).is_err(),
        "an unreadable cache passed as 'no black bars'"
    );
}

#[test]
fn only_a_box_inside_the_frame_is_taken_from_the_cache() {
    let dir = tempfile::TempDir::new().unwrap();
    let cache = dir.path().join("crop.cache");
    let cached = |text: &str| {
        std::fs::write(&cache, text).unwrap();
        detect(
            Path::new("/nonexistent/film.mkv"),
            60.0,
            &cache,
            "film",
            (640, 360),
            None,
        )
    };

    assert_eq!(
        cached("crop=480:276:72:8\n").unwrap().as_deref(),
        Some("crop=480:276:72:8")
    );
    assert_eq!(
        cached("crop=640:276:0:84").unwrap().as_deref(),
        Some("crop=640:276:0:84")
    );
    for text in [
        "crop=640:276",
        "garbage",
        "crop=640:362:0:0",
        "crop=640:276:0:86",
        "crop=480:276:73:8",
    ] {
        assert!(cached(text).is_err(), "{text:?} was taken as the crop");
    }
}

#[test]
fn a_box_off_center_is_a_lit_scene_even_when_large_enough_for_the_area_check() {
    let crop = |w, h, x, y| Some(Crop { w, h, x, y });
    assert_eq!(
        classify(crop(1400, 700, 100, 50), 1920, 1080),
        (None, false)
    );
    assert_eq!(
        classify(crop(1500, 1080, 420, 0), 1920, 1080),
        (None, false)
    );
}

#[test]
fn bars_a_few_lines_apart_like_pattern_bars_mkv_and_a_centered_windowbox_are_bars() {
    let crop = |w, h, x, y| Some(Crop { w, h, x, y });
    assert_eq!(
        classify(crop(640, 276, 0, 44), 640, 360),
        (crop(640, 276, 0, 44), true)
    );
    assert_eq!(
        classify(crop(1920, 800, 0, 140), 1920, 1080),
        (crop(1920, 800, 0, 140), true)
    );
    assert_eq!(
        classify(crop(1440, 800, 240, 140), 1920, 1080),
        (crop(1440, 800, 240, 140), true)
    );
}

const HD: f64 = 1920.0 * 1080.0 / 1e6;
const UHD: f64 = 3840.0 * 2160.0 / 1e6;

#[test]
fn cropdetect_samples_run_as_many_at_once_as_the_free_memory_holds() {
    assert_eq!(samples_at_once(4.9, UHD, 7), 7);
    assert_eq!(samples_at_once(2.0, UHD, 7), 3);
    assert_eq!(samples_at_once(1.0, HD, 7), 4);
    assert_eq!(samples_at_once(64.0, HD, 7), 7);
    assert_eq!(samples_at_once(0.2, UHD, 7), 1);
    for ram in [0.7, 1.3, 2.5, 3.1, 4.4] {
        let n = samples_at_once(ram, UHD, 7);
        assert!(
            n as f64 * ram_per_sample(UHD) <= ram,
            "{n} UHD samples in {ram} GiB"
        );
    }
}

#[test]
fn the_ram_per_sample_covers_the_peaks_measured_at_two_threads() {
    // GiB of one ffmpeg cropdetect, the larger of a window and the keyframe pass, with 18 CPUs visible.
    let measured = [((3840, 2160), 0.41), ((1920, 1080), 0.13)];
    let mp = |(w, h): (u32, u32)| f64::from(w) * f64::from(h) / 1e6;
    for (source, peak) in measured {
        let estimate = ram_per_sample(mp(source));
        assert!(estimate > peak, "{source:?}: {estimate:.2} GiB");
    }
}
