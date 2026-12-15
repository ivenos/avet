use super::*;

fn obu(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![(kind << 3) | 0x02];
    write_leb128(payload.len(), &mut out);
    out.extend_from_slice(payload);
    out
}

fn ivf(tus: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"DKIF".to_vec();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"AV01");
    out.extend_from_slice(&[0x80, 0x07, 0x38, 0x04]);
    out.extend_from_slice(&24u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(tus.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    for (pts, tu) in tus.iter().enumerate() {
        write_ivf_frame(&mut out, pts as u64, tu).unwrap();
    }
    out
}

fn frames(data: &[u8]) -> Vec<Vec<u8>> {
    let mut r = std::io::Cursor::new(data);
    read_ivf_header(&mut r, Path::new("t.ivf")).unwrap();
    std::iter::from_fn(|| read_ivf_frame(&mut r).unwrap().map(|(_, tu)| tu)).collect()
}

fn kinds(tu: &[u8]) -> Vec<u8> {
    parse_obus(tu).unwrap().iter().map(|o| o.kind).collect()
}

const TD: u8 = 2;

#[test]
fn a_frame_size_past_the_end_of_the_file_is_an_error_not_an_allocation() {
    let mut data = ivf(&[]);
    data.extend_from_slice(&u32::MAX.to_le_bytes());
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(b"four");

    let mut r = std::io::Cursor::new(data);
    read_ivf_header(&mut r, Path::new("t.ivf")).unwrap();
    assert!(read_ivf_frame(&mut r).is_err());
}

#[test]
fn a_frame_cut_off_by_a_full_disk_is_not_counted() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("00001.ivf");
    let tu = [obu(TD, &[]), obu(OBU_FRAME, &[0x10, 0xAA, 0xBB])].concat();
    let data = ivf(&[tu.clone(), tu.clone()]);

    std::fs::write(&path, &data).unwrap();
    assert_eq!(ivf_frame_count(&path).unwrap(), 2);
    for cut in [1, tu.len() + 6] {
        std::fs::write(&path, &data[..data.len() - cut]).unwrap();
        assert_eq!(ivf_frame_count(&path).unwrap(), 1, "cut {cut} bytes");
    }
}

#[test]
fn a_file_still_being_written_is_counted_on_from_the_last_whole_frame() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("00001.ivf");
    let tu = [obu(TD, &[]), obu(OBU_FRAME, &[0x10, 0xAA, 0xBB])].concat();
    let data = ivf(&[tu.clone(), tu.clone(), tu.clone()]);
    let frame = 12 + tu.len();
    let mut counter = IvfFrames::default();

    assert!(counter.read(&path).is_err(), "not created yet");
    for (written, frames) in [
        (32, 0),
        (32 + 5, 0),
        (32 + frame - 1, 0),
        (32 + frame, 1),
        (32 + frame + 12, 1),
        (32 + 2 * frame, 2),
        (32 + 3 * frame - 1, 2),
    ] {
        std::fs::write(&path, &data[..written]).unwrap();
        assert_eq!(counter.read(&path).unwrap(), frames, "{written} bytes");
        assert_eq!(
            counter.read(&path).unwrap(),
            frames,
            "{written} bytes again"
        );
    }

    let mut grown = data.clone();
    grown[32..32 + 2 * frame].fill(0xFF);
    std::fs::write(&path, &grown).unwrap();
    assert_eq!(
        counter.read(&path).unwrap(),
        3,
        "read on, not from the start"
    );
    assert_eq!(ivf_frame_count(&path).unwrap(), 0);

    let mut early = IvfFrames::default();
    std::fs::write(&path, &data[..20]).unwrap();
    assert!(early.read(&path).is_err(), "half a file header");
    std::fs::write(&path, &data).unwrap();
    assert_eq!(early.read(&path).unwrap(), 3);
}

#[test]
fn leb128_round_trips_multi_byte_sizes() {
    for value in [0usize, 127, 128, 300, 1 << 20] {
        let mut buf = Vec::new();
        write_leb128(value, &mut buf);
        assert_eq!(read_leb128(&buf, 0), Some((value as u64, buf.len())));
    }
}

#[test]
fn metadata_lands_before_each_shown_frame_and_never_on_a_hidden_one() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("00001.ivf");
    // Key frame; hidden ARF plus shown frame; show_existing_frame of the ARF.
    let tus = [
        [
            obu(TD, &[]),
            obu(OBU_SEQUENCE_HEADER, &[0x00, 0x00]),
            obu(OBU_FRAME, &[0x10, 0xAA]),
        ]
        .concat(),
        [
            obu(TD, &[]),
            obu(OBU_FRAME, &[0x20, 0xBB]),
            obu(OBU_FRAME, &[0x30, 0xCC]),
        ]
        .concat(),
        [obu(TD, &[]), obu(OBU_FRAME_HEADER, &[0x80])].concat(),
    ];
    std::fs::write(&path, ivf(&tus)).unwrap();

    let big = vec![0xB5; 200];
    let messages = vec![
        vec![vec![0xB5, 1]],
        vec![big.clone(), vec![0xB5, 2]],
        vec![vec![0xB5, 3]],
    ];
    insert_t35_metadata(&path, &messages).unwrap();

    let out = frames(&std::fs::read(&path).unwrap());
    assert_eq!(
        kinds(&out[0]),
        [TD, OBU_SEQUENCE_HEADER, OBU_METADATA, OBU_FRAME]
    );
    assert_eq!(
        kinds(&out[1]),
        [TD, OBU_FRAME, OBU_METADATA, OBU_METADATA, OBU_FRAME]
    );
    assert_eq!(kinds(&out[2]), [TD, OBU_METADATA, OBU_FRAME_HEADER]);

    let second = parse_obus(&out[1]).unwrap();
    assert_eq!(second[1].payload, [0x20, 0xBB]);
    let mut expected = vec![METADATA_TYPE_ITUT_T35];
    expected.extend_from_slice(&big);
    expected.push(0x80);
    assert_eq!(second[2].payload, expected);
    assert!(!dir.path().join("00001.ivf.part").exists());
}

#[test]
fn extension_headers_and_still_pictures_are_read_right() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("00001.ivf");
    let with_extension = [vec![(OBU_FRAME << 3) | 0x06, 0x08, 0x02], vec![0x10, 0xAA]].concat();
    // reduced_still_picture_header: no show bits, every frame is shown.
    let tus = [
        [
            obu(OBU_SEQUENCE_HEADER, &[0x08]),
            obu(OBU_FRAME, &[0x00, 0xBB]),
        ]
        .concat(),
        with_extension.clone(),
    ];
    std::fs::write(&path, ivf(&tus)).unwrap();

    insert_t35_metadata(&path, &[vec![vec![0xB5, 1]], vec![vec![0xB5, 2]]]).unwrap();

    let out = frames(&std::fs::read(&path).unwrap());
    assert_eq!(
        kinds(&out[0]),
        [OBU_SEQUENCE_HEADER, OBU_METADATA, OBU_FRAME]
    );
    assert_eq!(kinds(&out[1]), [OBU_METADATA, OBU_FRAME]);
    assert!(out[1].ends_with(&with_extension));
}

#[test]
fn a_frame_count_that_does_not_match_the_decode_is_an_error() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("00001.ivf");
    let tu = [obu(TD, &[]), obu(OBU_FRAME, &[0x10])].concat();
    std::fs::write(&path, ivf(&[tu.clone(), tu])).unwrap();

    assert!(insert_t35_metadata(&path, &[vec![]]).is_err());
    assert!(insert_t35_metadata(&path, &[vec![], vec![], vec![]]).is_err());
}

#[test]
fn joined_chunks_count_on_across_the_seam() {
    let dir = tempfile::TempDir::new().unwrap();
    let tu = |b: u8| [obu(TD, &[]), obu(OBU_FRAME, &[0x10, b])].concat();
    let a = dir.path().join("a.ivf");
    let b = dir.path().join("b.ivf");
    std::fs::write(&a, ivf(&[tu(1), tu(2)])).unwrap();
    std::fs::write(&b, ivf(&[tu(3)])).unwrap();

    let out = dir.path().join("video.ivf");
    assert_eq!(concat_ivf(&[a, b], &out).unwrap(), 3);

    let data = std::fs::read(&out).unwrap();
    assert_eq!(u32::from_le_bytes(data[24..28].try_into().unwrap()), 3);
    let pts: Vec<u64> = (0..3)
        .scan(32usize, |pos, _| {
            let size = u32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap()) as usize;
            let pts = u64::from_le_bytes(data[*pos + 4..*pos + 12].try_into().unwrap());
            *pos += 12 + size;
            Some(pts)
        })
        .collect();
    assert_eq!(pts, [0, 1, 2]);
    assert_eq!(frames(&data), [tu(1), tu(2), tu(3)]);

    assert_eq!(ivf_frame_count(&dir.path().join("a.ivf")).unwrap(), 2);
    assert_eq!(ivf_frame_count(&out).unwrap(), 3);

    let mut other_rate = ivf(&[tu(4)]);
    other_rate[16..20].copy_from_slice(&30u32.to_le_bytes());
    let c = dir.path().join("c.ivf");
    std::fs::write(&c, other_rate).unwrap();
    assert!(concat_ivf(&[dir.path().join("a.ivf"), c], &out).is_err());
}

use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Picture {
    Hidden(Vec<u8>),
    Shown(Vec<u8>),
    ShowExisting(Vec<u8>),
}

fn picture() -> impl Strategy<Value = Picture> {
    let body = prop::collection::vec(any::<u8>(), 0..40);
    prop_oneof![
        (any::<u8>(), body.clone())
            .prop_map(|(b, rest)| Picture::Hidden([vec![b & 0x6F], rest].concat())),
        (any::<u8>(), body.clone())
            .prop_map(|(b, rest)| Picture::Shown([vec![(b & 0x7F) | 0x10], rest].concat())),
        (any::<u8>(), body)
            .prop_map(|(b, rest)| Picture::ShowExisting([vec![b | 0x80], rest].concat())),
    ]
}

/// Temporal units of hidden frames followed by one shown frame, with padding around.
fn temporal_units() -> impl Strategy<Value = Vec<Vec<u8>>> {
    let tu = (
        prop::collection::vec(picture(), 0..4),
        picture(),
        any::<bool>(),
        prop::collection::vec(any::<u8>(), 0..300),
    )
        .prop_map(|(mut hidden, shown, pad, padding)| {
            hidden.retain(|p| matches!(p, Picture::Hidden(_)));
            let shown = match shown {
                Picture::Hidden(b) => Picture::Shown([vec![0x10], b].concat()),
                p => p,
            };
            let mut out = obu(TD, &[]);
            for p in hidden.iter().chain(std::iter::once(&shown)) {
                out.extend(match p {
                    Picture::Hidden(b) | Picture::Shown(b) => obu(OBU_FRAME, b),
                    Picture::ShowExisting(b) => obu(OBU_FRAME_HEADER, b),
                });
            }
            if pad {
                out.extend(obu(15, &padding));
            }
            out
        });
    prop::collection::vec(tu, 1..12).prop_map(|mut tus| {
        tus[0] = [obu(OBU_SEQUENCE_HEADER, &[0x00, 0x00]), tus[0].clone()].concat();
        tus
    })
}

fn metadata_changes_nothing_else(
    tus: &[Vec<u8>],
    messages: &[Vec<Vec<u8>>],
) -> Result<(), TestCaseError> {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("c.ivf");
    std::fs::write(&path, ivf(tus)).unwrap();

    insert_t35_metadata(&path, messages).unwrap();
    let out = frames(&std::fs::read(&path).unwrap());
    prop_assert_eq!(out.len(), tus.len());

    for ((got, original), wanted) in out.iter().zip(tus).zip(messages) {
        let obus = parse_obus(got).unwrap();
        let stripped: Vec<u8> = obus
            .iter()
            .filter(|o| o.kind != OBU_METADATA)
            .flat_map(|o| o.raw.to_vec())
            .collect();
        prop_assert_eq!(&stripped, original);

        let shown = obus.iter().position(|o| is_shown_frame(o, false)).unwrap();
        let before: Vec<&[u8]> = obus[..shown]
            .iter()
            .rev()
            .take_while(|o| o.kind == OBU_METADATA)
            .map(|o| o.payload)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        prop_assert_eq!(before.len(), wanted.len());
        for (payload, message) in before.iter().zip(wanted) {
            let expected = [&[METADATA_TYPE_ITUT_T35][..], message, &[0x80]].concat();
            prop_assert_eq!(*payload, expected.as_slice());
        }
        prop_assert_eq!(
            obus.iter().filter(|o| o.kind == OBU_METADATA).count(),
            wanted.len()
        );
    }
    Ok(())
}

proptest! {
    #[test]
    fn inserting_metadata_changes_nothing_but_the_metadata(
        tus in temporal_units(),
        seed in prop::collection::vec(prop::collection::vec(prop::collection::vec(any::<u8>(), 1..200), 0..3), 12),
    ) {
        metadata_changes_nothing_else(&tus, &seed[..tus.len()])?;
    }

    #[test]
    fn joining_keeps_every_frame_in_order(sizes in prop::collection::vec(1usize..20, 1..8)) {
        let dir = tempfile::TempDir::new().unwrap();
        let mut inputs = Vec::new();
        let mut expected = Vec::new();
        for (c, n) in sizes.iter().enumerate() {
            let tus: Vec<Vec<u8>> = (0..*n).map(|i| [obu(TD, &[]), obu(OBU_FRAME, &[0x10, c as u8, i as u8])].concat()).collect();
            let path = dir.path().join(format!("{c}.ivf"));
            std::fs::write(&path, ivf(&tus)).unwrap();
            expected.extend(tus);
            inputs.push(path);
        }
        let out = dir.path().join("video.ivf");
        prop_assert_eq!(concat_ivf(&inputs, &out).unwrap(), expected.len() as u64);
        let data = std::fs::read(&out).unwrap();
        prop_assert_eq!(frames(&data), expected);
    }

    #[test]
    fn leb128_round_trips(value in 0usize..(1 << 56)) {
        let mut buf = Vec::new();
        write_leb128(value, &mut buf);
        prop_assert_eq!(read_leb128(&buf, 0), Some((value as u64, buf.len())));
    }
}

#[test]
fn a_frame_shown_again_counts_as_shown() {
    let tu = [
        obu(OBU_SEQUENCE_HEADER, &[0x00, 0x00]),
        obu(TD, &[]),
        obu(OBU_FRAME_HEADER, &[0x80]),
    ]
    .concat();
    metadata_changes_nothing_else(&[tu], &[vec![]]).unwrap();
}

#[test]
fn av1c_keeps_the_sequence_header_and_static_hdr_only() {
    let seq = obu(OBU_SEQUENCE_HEADER, &[0x00, 0x00, 0x00]);
    let mdcv = obu(OBU_METADATA, &[METADATA_TYPE_HDR_MDCV, 1, 2, 0x80]);
    let t35 = obu(
        OBU_METADATA,
        &[METADATA_TYPE_ITUT_T35, 0xB5, 0x00, 0x3C, 0x80],
    );
    let av1c = [vec![0x81, 0x05, 0x4c, 0x00], seq.clone(), mdcv.clone(), t35].concat();

    let trimmed = av1c_without_frame_metadata(&av1c).unwrap();
    assert_eq!(trimmed, [vec![0x81, 0x05, 0x4c, 0x00], seq, mdcv].concat());
    assert_eq!(av1c_without_frame_metadata(&trimmed), None);
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

// Sequence headers from SVT-AV1, SVT-AV1-Essential, SVT-AV1-HDR and aomenc, with the
// film_grain_params_present and color_range that ffmpeg's trace_headers reads in them.
const SEQUENCE_HEADERS: &[(&str, &str, bool, bool)] = &[
    ("svt-av1", "020000051daff5895f2808", false, false),
    (
        "svt-av1 --film-grain 20",
        "020000051daff5895f2818",
        true,
        false,
    ),
    (
        "svt-av1 --film-grain 20 --color-range 1",
        "020000051daff5895f2918",
        true,
        true,
    ),
    (
        "essential --film-grain -1",
        "020000051daff5895f2818",
        true,
        false,
    ),
    ("hdr --noise 50", "020000051daff5895f2838", true, false),
    (
        "hdr with PQ tags",
        "020000051daff5895f2a12201228",
        false,
        false,
    ),
    ("aomenc", "00000002afff9b5f3008", false, false),
    (
        "aomenc --denoise-noise-level",
        "00000002afff9b5f3018",
        true,
        false,
    ),
    ("aomenc monochrome", "00000002afff9b5f3440", false, false),
    (
        "aomenc monochrome grain",
        "00000002afff9b5f34c0",
        true,
        false,
    ),
    ("aomenc 12-bit", "40000002afff9b5f3c61", false, false),
    ("aomenc 12-bit grain", "40000002afff9b5f3c63", true, false),
    ("aomenc 4:2:2", "40000002afff9b5f3830", true, false),
    ("aomenc 4:4:4", "20000002afff9b5f30c0", true, false),
    ("aomenc sRGB", "20000002afff9b5f3404340180", true, true),
    (
        "aomenc timing info",
        "040000000400000063400000baafff9b5f3018",
        true,
        false,
    ),
    (
        "aomenc decoder model",
        "040000000400000061780000000a530000035f915f90baafff9b5f3018",
        true,
        false,
    ),
    ("aomenc frame ids", "00000002affff036be6030", true, false),
    (
        "aomenc level 4.0 with tier",
        "0000006157ffcdaf980c",
        true,
        false,
    ),
    ("aomenc still picture", "18157ffdb018", true, false),
];

#[test]
fn film_grain_and_range_are_read_from_every_kind_of_sequence_header() {
    for &(made_by, hex, film_grain, full_range) in SEQUENCE_HEADERS {
        assert_eq!(
            parse_sequence_header(&unhex(hex)),
            Some(SequenceHeader {
                film_grain,
                full_range
            }),
            "{made_by}"
        );
    }
}

#[test]
fn a_sequence_header_cut_short_reads_as_none() {
    for &(made_by, hex, ..) in SEQUENCE_HEADERS {
        let header = unhex(hex);
        let last_field_byte = header.len() - 2;
        assert_eq!(
            parse_sequence_header(&header[..last_field_byte]),
            None,
            "{made_by}"
        );
    }
}

#[test]
fn the_sequence_header_is_found_in_the_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("probe.ivf");
    let grain = unhex("020000051daff5895f2818");
    let frame = obu(OBU_FRAME, &[0x10, 0xAA]);
    let tu = [
        obu(TD, &[]),
        obu(OBU_SEQUENCE_HEADER, &grain),
        frame.clone(),
    ]
    .concat();
    std::fs::write(&path, ivf(&[tu, [obu(TD, &[]), frame.clone()].concat()])).unwrap();
    assert_eq!(
        sequence_header(&path).unwrap(),
        SequenceHeader {
            film_grain: true,
            full_range: false
        }
    );

    std::fs::write(&path, ivf(&[[obu(TD, &[]), frame].concat()])).unwrap();
    assert!(sequence_header(&path).is_err());
}
