use super::*;

#[test]
fn a_matroska_track_is_matched_by_position_because_ffprobe_reports_no_id() {
    let track = |id, number| Identified {
        id,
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
            number: Some(3),
            language: None,
        },
        Identified {
            id: 3,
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
