use super::*;

#[test]
fn a_matroska_track_is_matched_by_position_because_ffprobe_reports_no_id() {
    let track = |id, number| Identified {
        id,
        codec: String::new(),
        number: Some(number),
        language: None,
    };
    let tracks = vec![track(2, 3), track(3, 4)];
    let matched = |index, id, streams| {
        same_track(&tracks, |t| t.number, index, id, streams)
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>()
    };

    // MP4 and MPEG-TS: ffprobe prints the id, and the number decides.
    assert_eq!(matched(0, Some("0x4"), 2), [3]);
    assert_eq!(matched(1, Some("0x3"), 2), [2]);
    assert_eq!(matched(0, Some("0x4"), 3), [3]);

    // Matroska: no id at all, so the second subtitle stream is the second track.
    assert_eq!(matched(1, None, 2), [3]);
    assert_eq!(matched(0, None, 2), [2]);
    assert!(matched(2, None, 2).is_empty());

    // An id mkvmerge does not list stays unmatched rather than falling back.
    assert!(matched(0, Some("0x99"), 2).is_empty());
}

#[test]
fn no_track_is_matched_by_position_when_the_tools_list_a_different_number() {
    let tracks = [
        Identified {
            id: 2,
            codec: String::new(),
            number: Some(3),
            language: None,
        },
        Identified {
            id: 3,
            codec: String::new(),
            number: Some(4),
            language: None,
        },
    ];
    assert!(same_track(&tracks, |t| t.number, 0, None, 3).is_empty());
    assert!(same_track(&tracks, |t| t.number, 1, None, 1).is_empty());
}

#[test]
fn only_what_ffmpeg_can_write_into_matroska_is_extracted() {
    for codec in [
        "subrip",
        "ass",
        "webvtt",
        "dvd_subtitle",
        "hdmv_pgs_subtitle",
        "dvb_subtitle",
    ] {
        assert_eq!(
            route(codec),
            Route::ExtractWithFfmpeg(None),
            "{codec} should be extracted as it is"
        );
    }
    assert_eq!(route("mov_text"), Route::ExtractWithFfmpeg(Some("srt")));

    for codec in ["ttml", "dvb_teletext", "eia_608", "unknown"] {
        assert_eq!(
            route(codec),
            Route::FromSourceWithMkvmerge,
            "{codec} should go through mkvmerge"
        );
    }
}

#[test]
fn a_file_name_reaches_the_movie_filter_through_both_levels_of_escaping() {
    assert_eq!(
        movie_with_captions(r"/in/a'b:c,d[e]f;g\h=i ü %s.ts"),
        r"movie=filename=/in/a\\\'b\\:c\,d\[e\]f\;g\\\\h\\=i ü %s.ts:s=v\\:0[out0+subcc]"
    );
}

#[test]
fn captions_lose_the_top_left_anchor_and_monospace_font_and_keep_italics() {
    let decoded = "1\n00:00:00,934 --> 00:00:03,003\n<font face=\"Monospace\">{\\an7}(<i> chatter</i> )\n>> Safety first </font>\n\n";
    assert_eq!(
        plain_captions(decoded),
        "1\n00:00:00,934 --> 00:00:03,003\n(<i> chatter</i> )\n>> Safety first\n\n"
    );
}

#[test]
fn a_caption_keeps_its_color() {
    let decoded = "1\n00:00:01,301 --> 00:00:03,303\n<font face=\"Monospace\">{\\an7}<font color=\"#00ff00\">HELLO </font>\nthere </font>\n\n2\n00:00:04,000 --> 00:00:05,000\n<font face=\"Monospace\">{\\an7}WORLD </font>\n\n";
    assert_eq!(
        plain_captions(decoded),
        "1\n00:00:01,301 --> 00:00:03,303\n<font color=\"#00ff00\">HELLO </font>\nthere\n\n2\n00:00:04,000 --> 00:00:05,000\nWORLD\n\n"
    );
}
