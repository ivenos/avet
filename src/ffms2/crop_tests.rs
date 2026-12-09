use super::Crop;

fn c(w: u32, h: u32, x: u32, y: u32) -> Crop {
    Crop { w, h, x, y }
}

#[test]
fn parses_both_spellings_and_rejects_short_lists() {
    assert_eq!(
        Crop::from_str("crop=640:360:0:60"),
        Some(c(640, 360, 0, 60))
    );
    assert_eq!(Crop::from_str("640:360:0:60"), Some(c(640, 360, 0, 60)));
    assert_eq!(Crop::from_str("640:360"), None);
    assert_eq!(Crop::from_str("640:360:0:60:8"), None);
}

#[test]
fn normalize_rounds_every_edge_to_even() {
    assert_eq!(
        c(641, 361, 1, 61).normalized(1920, 1080),
        Some(c(640, 360, 0, 60))
    );
}

#[test]
fn normalize_rejects_a_rectangle_outside_the_source() {
    // The crop cache is plain text and survives a profile change.
    assert_eq!(c(1920, 800, 0, 140).normalized(1280, 720), None);
    assert_eq!(c(640, 360, 700, 0).normalized(1280, 720), None);
    assert_eq!(c(0, 360, 0, 0).normalized(1280, 720), None);
    assert_eq!(c(u32::MAX, 2, 4, 0).normalized(1280, 720), None);
}

#[test]
fn normalize_accepts_a_crop_that_exactly_fills_the_source() {
    assert_eq!(
        c(1280, 720, 0, 0).normalized(1280, 720),
        Some(c(1280, 720, 0, 0))
    );
}

#[test]
fn union_covers_both_samples() {
    // One sample sees bars, another sees content lower down.
    assert_eq!(
        c(640, 360, 0, 60).union(c(640, 400, 0, 40)),
        c(640, 400, 0, 40)
    );
    assert_eq!(
        c(600, 360, 20, 60).union(c(640, 360, 0, 60)),
        c(640, 360, 0, 60)
    );
}

#[test]
fn to_filter_round_trips() {
    let crop = c(640, 360, 0, 60);
    assert_eq!(crop.to_filter(), "crop=640:360:0:60");
    assert_eq!(Crop::from_str(&crop.to_filter()), Some(crop));
}

#[test]
fn chroma_planes_match_what_a_y4m_reader_expects() {
    use super::{PixelSubsampling, VideoSource};

    // 853x480 4:2:0 needs 427x240 chroma; 426 columns puts every frame 480 bytes short.
    let geom = |ss, w, h| {
        let (cw, ch, _, _) = VideoSource::chroma_geometry(ss, w, h, 0, 0);
        (cw, ch)
    };
    assert_eq!(geom(PixelSubsampling::Yuv420, 853, 480), (427, 240));
    assert_eq!(geom(PixelSubsampling::Yuv420, 1920, 1080), (960, 540));
    assert_eq!(geom(PixelSubsampling::Yuv420, 640, 361), (320, 181));
    assert_eq!(geom(PixelSubsampling::Yuv422, 853, 480), (427, 480));
    assert_eq!(geom(PixelSubsampling::Yuv444, 853, 481), (853, 481));

    // An even crop keeps the chroma offset exact, which is why odd edges are rejected.
    assert_eq!(
        VideoSource::chroma_geometry(PixelSubsampling::Yuv420, 640, 360, 20, 60),
        (320, 180, 10, 30)
    );
}
