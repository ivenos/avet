use super::*;

#[test]
fn the_last_idet_summary_is_read() {
    let stderr = "[Parsed_idet_0 @ 0x1] Multi frame detection: TFF:     0 BFF:     0 Progressive:     0 Undetermined:     0\n\
                      [Parsed_idet_0 @ 0x2] Single frame detection: TFF:    90 BFF:     3 Progressive:     8 Undetermined:     0\n\
                      [Parsed_idet_0 @ 0x2] Multi frame detection: TFF:   101 BFF:     0 Progressive:     2 Undetermined:     0\n";
    assert_eq!(
        parse_idet(stderr),
        Counts {
            tff: 101,
            bff: 0,
            progressive: 2
        }
    );
    assert_eq!(parse_idet("no summary"), Counts::default());
}

#[test]
fn only_a_verdict_detect_wrote_itself_is_taken_from_the_cache() {
    let dir = tempfile::TempDir::new().unwrap();
    let cache = dir.path().join("interlace.cache");
    let cached = || detect(Path::new("/nonexistent/film.mkv"), 60.0, &cache, "film");

    for (text, order) in [
        ("tff", Some(FieldOrder::Tff)),
        ("bff\n", Some(FieldOrder::Bff)),
        ("progressive", None),
    ] {
        std::fs::write(&cache, text).unwrap();
        assert_eq!(cached().unwrap(), order, "{text:?}");
    }
    std::fs::write(&cache, "tf").unwrap();
    assert!(cached().is_err(), "a cut-off cache passed as progressive");
}

#[test]
fn the_flags_are_read_where_idet_looks_counted_from_the_container_start() {
    assert_eq!(
        sampled_intervals(0.0, 100.0),
        "20.000%+#5,50.000%+#5,80.000%+#5"
    );
    assert_eq!(
        sampled_intervals(10.0, 18.0),
        "13.600%+#5,19.000%+#5,24.400%+#5"
    );
}

#[test]
fn fields_in_one_order_are_interlaced_and_a_random_mix_is_not() {
    let counts = |tff, bff, progressive| Counts {
        tff,
        bff,
        progressive,
    };
    assert_eq!(counts(101, 0, 0).verdict(), Some(FieldOrder::Tff));
    assert_eq!(counts(3, 280, 17).verdict(), Some(FieldOrder::Bff));
    assert_eq!(counts(60, 2, 400).verdict(), Some(FieldOrder::Tff));

    assert_eq!(counts(38, 40, 23).verdict(), None);
    assert_eq!(counts(0, 0, 600).verdict(), None);
    assert_eq!(counts(12, 0, 580).verdict(), None);
    assert_eq!(counts(30, 10, 0).verdict(), None);
    assert_eq!(counts(40, 10, 0).verdict(), Some(FieldOrder::Tff));
}
