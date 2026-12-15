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
    let whole = Crop {
        w: 640,
        h: 360,
        x: 0,
        y: 0,
    };
    let cached = |path: &Path| {
        detect(
            Path::new("/nonexistent/film.mkv"),
            60.0,
            path,
            "film",
            (640, 360),
            whole,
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
fn only_a_box_inside_the_visible_picture_is_taken_from_the_cache() {
    let dir = tempfile::TempDir::new().unwrap();
    let cache = dir.path().join("crop.cache");
    let visible = Crop {
        w: 640,
        h: 276,
        x: 0,
        y: 8,
    };
    let cached = |text: &str| {
        std::fs::write(&cache, text).unwrap();
        detect(
            Path::new("/nonexistent/film.mkv"),
            60.0,
            &cache,
            "film",
            (640, 360),
            visible,
        )
    };

    assert_eq!(
        cached("crop=480:276:72:8\n").unwrap().as_deref(),
        Some("crop=480:276:72:8")
    );
    assert_eq!(
        cached("crop=640:276:0:8").unwrap().as_deref(),
        Some("crop=640:276:0:8")
    );
    for text in [
        "crop=640:276",
        "garbage",
        "crop=640:296:0:0",
        "crop=640:276:0:10",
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
