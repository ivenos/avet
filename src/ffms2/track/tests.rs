use super::*;

const VIDEO: u8 = ffi::AVMEDIA_TYPE_VIDEO as u8;

fn track(pts: &[i64]) -> Track {
    let entries = pts
        .iter()
        .enumerate()
        .map(|(i, &pts)| Entry {
            pts,
            dts: i as i64,
            file_pos: i as i64 * 100,
            key: i == 0,
            ..Entry::default()
        })
        .collect();
    Track {
        kind: VIDEO,
        time_base: (1000, 90_000),
        has_timestamps: true,
        entries,
        ..Track::default()
    }
}

fn joined(pts: &[i64]) -> Track {
    let mut t = track(pts);
    t.discontinuous = true;
    for e in &mut t.entries {
        e.dts = e.pts;
    }
    t
}

fn finished(mut track: Track) -> Track {
    track.finish(Traits::default()).unwrap();
    track
}

fn pts(track: &Track) -> Vec<i64> {
    track.entries.iter().map(|e| e.pts).collect()
}

fn decode_order(track: &Track) -> Vec<usize> {
    track.entries.iter().map(|e| e.decode_position).collect()
}

fn with_types(mut track: Track, types: &str) -> Track {
    for (e, t) in track.entries.iter_mut().zip(types.chars()) {
        e.picture_type = match t {
            'I' => ffi::AV_PICTURE_TYPE_I,
            'P' => ffi::AV_PICTURE_TYPE_P,
            _ => ffi::AV_PICTURE_TYPE_B,
        };
    }
    track
}

#[test]
fn frames_are_listed_as_shown_and_still_known_as_decoded() {
    let t = finished(track(&[0, 40, 20, 10, 30]));
    assert_eq!(pts(&t), [0, 10, 20, 30, 40]);
    let decoded: Vec<_> = (0..5)
        .map(|n| t.entries[t.entries[n].nth_decoded].pts)
        .collect();
    assert_eq!(decoded, [0, 40, 20, 10, 30]);
}

#[test]
fn a_broken_last_packet_at_the_start_time_is_dropped() {
    assert_eq!(pts(&finished(track(&[0, 10, 20, 0]))), [0, 10, 20]);
    assert_eq!(pts(&finished(track(&[0, 0]))), [0, 0]);
}

#[test]
fn a_short_cut_that_starts_with_its_last_frame_loses_none() {
    assert_eq!(pts(&finished(track(&[20, 0, 10]))), [0, 10, 20]);
}

#[test]
fn frames_with_decode_times_only_are_ordered_by_their_types() {
    let t = finished(with_types(track(&[0, 10, 20, 30, 40, 50]), "IPBBPB"));
    assert_eq!(decode_order(&t), [0, 2, 3, 1, 5, 4]);
    assert_eq!(pts(&t), [0, 10, 20, 30, 40, 50]);
    assert_eq!(t.reorder_depth, 1);
}

#[test]
fn frames_with_decode_times_only_are_ordered_by_their_count() {
    let mut t = with_types(track(&[0, 10, 20, 30, 40, 50, 60, 70]), "IPBBPIPB");
    for (e, n) in t.entries.iter_mut().zip([0, 8, 4, 2, 12, 0, 4, 2]) {
        e.picture_order = n;
    }
    t.entries[5].key = true;
    t.finish(Traits {
        counts_pictures: true,
        ..Traits::default()
    })
    .unwrap();
    assert_eq!(decode_order(&t), [0, 3, 2, 1, 4, 5, 7, 6]);
}

#[test]
fn frames_with_the_same_timestamp_are_ordered_by_their_count() {
    for discontinuous in [false, true] {
        let mut t = track(&[0, 30, 30, 10, 50]);
        for (e, n) in t.entries.iter_mut().zip([0, 8, 6, 2, 10]) {
            e.picture_order = n;
        }
        t.discontinuous = discontinuous;
        t.finish(Traits {
            counts_pictures: true,
            ..Traits::default()
        })
        .unwrap();
        assert_eq!(decode_order(&t), [0, 3, 2, 1, 4]);
    }
}

#[test]
fn the_picture_count_outweighs_wrong_timestamps() {
    for discontinuous in [false, true] {
        let mut t = track(&[0, 31, 32, 10, 50]);
        for (e, n) in t.entries.iter_mut().zip([0, 8, 6, 2, 10]) {
            e.picture_order = n;
        }
        t.discontinuous = discontinuous;
        t.finish(Traits {
            counts_pictures: true,
            ..Traits::default()
        })
        .unwrap();
        assert_eq!(decode_order(&t), [0, 3, 2, 1, 4]);
        assert_eq!(pts(&t), [0, 10, 31, 32, 50]);
    }
}

#[test]
fn timestamps_outweigh_the_count_after_a_damaged_packet() {
    let mut t = track(&[0, 30, 20, 10, 50]);
    for (e, n) in t.entries.iter_mut().zip([0, 5, 6, 2, 6]) {
        e.picture_order = n;
    }
    t.finish(Traits {
        counts_pictures: true,
        ..Traits::default()
    })
    .unwrap();
    assert_eq!(decode_order(&t), [0, 3, 2, 1, 4]);
}

#[test]
fn packets_read_again_by_an_edit_list_stay_between_the_frames_shown() {
    let mut t = track(&[0, 30, 10, 20, 0, 60, 40, 50]);
    for (e, n) in t.entries.iter_mut().zip([0, 6, 2, 4, 0, 6, 2, 4]) {
        e.picture_order = n;
    }
    t.entries[4].key = true;
    t.entries[4].hidden = true;
    t.entries[4].discarded = true;
    t.finish(Traits {
        counts_pictures: true,
        ..Traits::default()
    })
    .unwrap();
    let shown: Vec<_> = t.shown.iter().map(|&i| t.entries[i]).collect();
    let packets: Vec<_> = shown.iter().map(|e| e.decode_position).collect();
    let times: Vec<_> = shown.iter().map(|e| e.pts).collect();
    assert_eq!(packets, [0, 2, 3, 1, 6, 7, 5]);
    assert_eq!(times, [0, 10, 20, 30, 40, 50, 60]);
}

#[test]
fn a_count_that_starts_over_without_a_key_frame_begins_anew() {
    let mut t = track(&[0, 10, 20, 30]);
    for (e, n) in t.entries.iter_mut().zip([0, 200, 0, 2]) {
        e.picture_order = n;
    }
    t.finish(Traits {
        counts_pictures: true,
        resets_count: true,
        ..Traits::default()
    })
    .unwrap();
    assert_eq!(decode_order(&t), [0, 1, 2, 3]);
}

#[test]
fn an_hevc_count_that_falls_far_goes_on() {
    let mut t = track(&[0, 30, 10, 20, 40]);
    for (e, n) in t.entries.iter_mut().zip([0, 205, 100, 105, 261]) {
        e.picture_order = n;
    }
    t.finish(Traits {
        counts_pictures: true,
        ..Traits::default()
    })
    .unwrap();
    assert_eq!(decode_order(&t), [0, 2, 3, 1, 4]);
}

#[test]
fn a_track_without_b_frames_keeps_its_order_where_the_count_starts_over_early() {
    let mut t = with_types(track(&[0, 10, 20, 30, 40]), "IPPPP");
    for (e, n) in t.entries.iter_mut().zip([0, 2, 4, 2, 4]) {
        e.picture_order = n;
    }
    t.finish(Traits {
        counts_pictures: true,
        ..Traits::default()
    })
    .unwrap();
    assert_eq!(decode_order(&t), [0, 1, 2, 3, 4]);
}

#[test]
fn p_frames_shown_out_of_order_are_ordered_by_their_count() {
    let mut t = with_types(track(&[0, 10, 20, 30, 40]), "IPPPP");
    for (e, n) in t.entries.iter_mut().zip([0, 8, 4, 2, 6]) {
        e.picture_order = n;
    }
    t.finish(Traits {
        counts_pictures: true,
        ..Traits::default()
    })
    .unwrap();
    assert_eq!(decode_order(&t), [0, 3, 2, 4, 1]);
}

#[test]
fn the_types_of_mpeg_4_outweigh_wrong_timestamps() {
    let mut t = with_types(track(&[0, 20, 10, 30]), "IPBB");
    t.finish(Traits {
        orders_by_type: true,
        ..Traits::default()
    })
    .unwrap();
    assert_eq!(decode_order(&t), [0, 2, 3, 1]);
    assert_eq!(pts(&t), [0, 10, 20, 30]);
}

#[test]
fn frames_ordered_by_their_types_take_no_time_from_what_an_edit_list_hides() {
    let mut t = with_types(track(&[0, 20, 10, 50, 30, 40]), "IPBPBB");
    for n in [0, 1, 2] {
        t.entries[n].hidden = true;
    }
    t.entries[2].pts = 35;
    t.finish(Traits {
        orders_by_type: true,
        ..Traits::default()
    })
    .unwrap();
    let times: Vec<_> = t.shown.iter().map(|&i| t.entries[i].pts).collect();
    assert_eq!(times, [30, 40, 50]);
}

#[test]
fn timestamps_that_wrap_among_reordered_frames_go_on() {
    let end = 1i64 << 33;
    let mut t = track(&[end - 20, 20, 0, end - 10, 10, 30]);
    for (e, dts) in t.entries.iter_mut().zip([-40, -30, -20, -10, 0, 10]) {
        e.dts = (end + dts) % end;
    }
    t.discontinuous = true;
    t.finish(Traits {
        is_mpeg: true,
        wrap_bits: 33,
        ..Traits::default()
    })
    .unwrap();
    let from_end: Vec<_> = pts(&t).iter().map(|p| p - end).collect();
    assert_eq!(from_end, [-20, -10, 0, 10, 20, 30]);
    assert_eq!(decode_order(&t), [0, 3, 2, 4, 1, 5]);
    assert!(t.misread_by_ffms2);
}

#[test]
fn a_wrongly_timed_second_field_starts_no_section() {
    let mut t = track(&[100, 110, 140, 0, 120, 130, 160]);
    t.entries[3].second_field = true;
    t.discontinuous = true;
    let t = finished(t);
    let shown: Vec<_> = t.shown.iter().map(|&i| t.entries[i].pts).collect();
    assert_eq!(shown, [100, 110, 120, 130, 140, 160]);
}

#[test]
fn ffms2_misreads_what_its_rules_do_not_cover() {
    assert!(!finished(with_types(track(&[0, 20, 10]), "IPB")).misread_by_ffms2);
    assert!(finished(with_types(track(&[0, 10, 20]), "IPB")).misread_by_ffms2);

    let mut refresh = with_types(track(&[0, 10, 20]), "IPP");
    refresh.entries[1].key = true;
    assert!(finished(refresh).misread_by_ffms2);

    let mut early = track(&[-20, -10, 0]);
    assert!(finished(early.clone()).misread_by_ffms2);
    early.entries[0].hidden = true;
    assert!(!finished(early).misread_by_ffms2);

    let mut cut = track(&[0, 20, 10]);
    cut.has_timestamps = false;
    assert!(finished(cut).misread_by_ffms2);

    let mut standstill = with_types(track(&[0, 10, 20]), "IPP");
    standstill.entries[1].placeholder = true;
    assert!(finished(standstill).misread_by_ffms2);
}

#[test]
fn timestamps_go_on_after_a_jump_back() {
    let mut t = track(&[0, 10, 1000, 1010, 500, 520, 510]);
    t.discontinuous = true;
    let t = finished(t);
    assert_eq!(pts(&t), [0, 10, 1000, 1010, 1020, 1030, 1040]);
    let original: Vec<_> = t.entries.iter().map(|e| e.original_pts).collect();
    assert_eq!(original, [0, 10, 1000, 1010, 500, 510, 520]);
}

#[test]
fn only_a_fall_by_more_than_a_second_is_a_jump_back() {
    const SECOND: i64 = 90_000;
    let jumps = |pts: &[i64], uses_dts: bool| {
        let mut t = joined(pts);
        t.uses_dts = uses_dts;
        finished(t).jumps_back
    };
    for uses_dts in [false, true] {
        assert!(jumps(&[0, SECOND, 2 * SECOND, 0, SECOND], uses_dts));
        assert!(jumps(&[0, 0, 5 * SECOND, 0, SECOND], uses_dts));
        assert!(!jumps(&[0, 5 * SECOND, 6 * SECOND], uses_dts));
        // a broken packet at the end
        assert!(!jumps(&[0, 5 * SECOND, 6 * SECOND, 0], uses_dts));
        // a cut whose leading frames share a time
        assert!(!jumps(
            &[SECOND, SECOND / 2, SECOND / 2, 2 * SECOND],
            uses_dts
        ));
    }
    let mut field = track(&[2 * SECOND, 0, 2 * SECOND]);
    field.discontinuous = true;
    field.entries[1].second_field = true;
    assert!(!finished(field).jumps_back);
}

#[test]
fn a_b_frame_from_before_a_gap_is_no_jump_back() {
    let gap = 3 * 90_000;
    let mut t = track(&[0, 3000, 6000, 12_000 + gap, 9000, 15_000 + gap]);
    t.discontinuous = true;
    assert!(!finished(t).jumps_back);
}

#[test]
fn an_mpeg_track_with_a_missing_timestamp_goes_by_decode_times() {
    let mut t = track(&[50, ffi::AV_NOPTS_VALUE, 70]);
    t.finish(Traits {
        is_mpeg: true,
        ..Traits::default()
    })
    .unwrap();
    assert!(t.uses_dts);
    assert_eq!(pts(&t), [0, 1, 2]);
}

#[test]
fn a_second_field_without_a_position_of_its_own_is_not_shown() {
    let mut t = track(&[0, 10, 20, 30]);
    t.entries[1].file_pos = -1;
    t.entries[3].file_pos = t.entries[2].file_pos;
    let hides_fields = Traits {
        hides_fields: true,
        ..Traits::default()
    };
    let mut frames = t.clone();
    t.finish(hides_fields).unwrap();
    assert_eq!(t.shown, [0, 2]);

    for e in &mut frames.entries {
        e.whole_frame = true;
    }
    frames.finish(hides_fields).unwrap();
    assert_eq!(frames.shown, [0, 1, 2, 3]);
}

#[test]
fn the_key_frame_before_a_frame_is_shown_before_it_too() {
    let mut t = track(&[0, 10, 40, 20, 30, 50]);
    t.entries[2].key = true;
    let t = finished(t);
    let key_pts = |n| t.entries[t.entries[t.key_frame_before(n)].nth_decoded].pts;
    assert_eq!(key_pts(2), 0);
    assert_eq!(key_pts(3), 0);
    assert_eq!(key_pts(4), 40);
    assert_eq!(key_pts(5), 40);
    assert_eq!(key_pts(99), 40);
}

#[test]
fn earlier_key_frames_are_found_down_to_the_start() {
    let mut t = track(&[0, 10, 20, 30, 40]);
    (t.entries[0].key, t.entries[2].key) = (false, true);
    let t = finished(t);
    assert_eq!(t.earlier_key_frame(4), 2);
    assert_eq!(t.earlier_key_frame(2), 0);
    assert_eq!(t.earlier_key_frame(0), 0);
}

#[test]
fn a_packet_is_found_by_its_position_first() {
    let mut t = track(&[0, 10, 20, 30]);
    t.entries[2].file_pos = 100;
    t.entries[3].file_pos = -1;
    let t = finished(t);
    assert_eq!(t.find_packet(0, 99, true, false), Some(0));
    assert_eq!(t.find_packet(0, 0, false, false), None);
    assert_eq!(t.find_packet(100, 10, false, false), Some(1));
    assert_eq!(t.find_packet(100, 20, false, false), Some(2));
    assert_eq!(t.find_packet(-1, 30, false, false), Some(3));
    assert_eq!(t.find_packet(-1, 20, false, false), None);
}

#[test]
fn a_packet_read_twice_by_an_edit_list_is_told_apart() {
    let mut t = track(&[0, 10, 10]);
    t.entries[1].hidden = true;
    t.entries[2].file_pos = 100;
    let t = finished(t);
    assert_eq!(t.find_packet(100, 10, false, true), Some(1));
    assert_eq!(t.find_packet(100, 10, false, false), Some(2));
}

#[test]
fn a_second_field_belongs_to_the_frame_before_it() {
    let mut t = track(&[0, 30, 40, 10, 20]);
    t.entries[2].second_field = true;
    let t = finished(t);
    assert_eq!(t.frame_of_packet(1), Some(3));
    assert_eq!(t.frame_of_packet(2), Some(3));
    assert_eq!(t.frame_of_packet(3), Some(1));
    assert_eq!(t.frame_of_packet(5), None);
}

#[test]
fn a_written_track_reads_back_the_same() {
    let mut t = track(&[-30, 40, 20, 10, 30]);
    t.entries[3].second_field = true;
    t.entries[2].repeat_pict = -1;
    let t = finished(t);
    let mut file = Vec::new();
    t.write(&mut file).unwrap();
    let read = Track::read(&mut file.as_slice()).unwrap();

    let stored = |e: &Entry| Entry {
        dts: 0,
        picture_type: 0,
        ..*e
    };
    assert_eq!(
        read.entries,
        t.entries.iter().map(stored).collect::<Vec<_>>()
    );
    assert_eq!(read.shown, t.shown);
    assert_eq!(read.time_base, t.time_base);
}

#[test]
fn a_cut_or_damaged_track_is_refused() {
    let t = finished(track(&[0, 10, 20]));
    let mut file = Vec::new();
    t.write(&mut file).unwrap();
    assert!(Track::read(&mut &file[..file.len() - 1]).is_err());

    let first_order_field = 40 + 8 + 8 + 1 + 8 + 1;
    file[first_order_field + 1] = 0x7f;
    assert!(matches!(
        Track::read(&mut file.as_slice()),
        Err(Error::Index(_))
    ));
}
