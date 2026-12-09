use super::*;

fn element(id: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    write_vint(data.len() as u64, 2, &mut out);
    out.extend_from_slice(data);
    out
}

fn obu(kind: u8, payload: &[u8]) -> Vec<u8> {
    let size = match payload.len() {
        n @ 0..=127 => vec![n as u8],
        n => vec![(n & 0x7f) as u8 | 0x80, (n >> 7) as u8],
    };
    [vec![(kind << 3) | 0x02], size, payload.to_vec()].concat()
}

#[test]
fn a_tracks_size_past_the_end_of_the_file_is_an_error_not_an_allocation() {
    let file = [
        vec![0x1A, 0x45, 0xDF, 0xA3, 0x83, 0x42, 0x82, 0x88],
        vec![
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ],
        vec![
            0x16, 0x54, 0xAE, 0x6B, 0x01, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00,
        ],
    ]
    .concat();

    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("truncated.mkv");
    std::fs::write(&path, &file).unwrap();
    assert!(trim_av1_codec_private(&path).is_err());
}

#[test]
fn av1c_shrinks_in_place_and_nothing_after_it_moves() {
    let seq = obu(1, &[0x00, 0x00, 0x00]);
    let cll = obu(5, &[1, 0x03, 0xe8, 0x01, 0x90, 0x80]);
    let rpu = obu(
        5,
        &[
            4, 0xB5, 0x00, 0x3B, 0x00, 0x00, 0x08, 0x00, 0x37, 0xCD, 0x08, 0x80,
        ],
    );
    let av1c = [vec![0x81, 0x05, 0x4c, 0x00], seq.clone(), cll.clone(), rpu].concat();

    let entry = element(
        &[0xAE],
        &[
            element(&[0x86], b"V_AV1"),
            element(&[0x63, 0xA2], &av1c),
            element(&[0xB0], &[0x05, 0x00]),
        ]
        .concat(),
    );
    let tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &entry);
    let cluster = element(&[0x1F, 0x43, 0xB6, 0x75], &[0xE7, 0x81, 0x00]);
    let segment = element(
        &[0x18, 0x53, 0x80, 0x67],
        &[
            element(&[0x15, 0x49, 0xA9, 0x66], &[]),
            tracks,
            cluster.clone(),
        ]
        .concat(),
    );
    let file = [
        element(&[0x1A, 0x45, 0xDF, 0xA3], &[0x42, 0x82, 0x88]),
        segment,
    ]
    .concat();

    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("muxed.mkv");
    std::fs::write(&path, &file).unwrap();

    assert!(trim_av1_codec_private(&path).unwrap());
    let out = std::fs::read(&path).unwrap();
    assert_eq!(out.len(), file.len());
    assert!(out.ends_with(&cluster));

    let private_at = out.windows(2).position(|w| w == [0x63, 0xA2]).unwrap();
    let private = read_element(&out, private_at).unwrap();
    let data = &out[private.data..private.data + private.size.unwrap() as usize];
    assert_eq!(data, [vec![0x81, 0x05, 0x4c, 0x00], seq, cll].concat());

    let void = read_element(&out, private.data + data.len()).unwrap();
    assert_eq!(void.id, u64::from(VOID));
    let pixel_width = read_element(&out, void.data + void.size.unwrap() as usize).unwrap();
    assert_eq!(pixel_width.id, 0xB0);

    assert!(!trim_av1_codec_private(&path).unwrap());
}

fn muxed(codec_id: &[u8], av1c: &[u8]) -> Vec<u8> {
    let entry = element(
        &[0xAE],
        &[element(&[0x86], codec_id), element(&[0x63, 0xA2], av1c)].concat(),
    );
    let segment = element(
        &[0x18, 0x53, 0x80, 0x67],
        &element(&[0x16, 0x54, 0xAE, 0x6B], &entry),
    );
    [
        element(&[0x1A, 0x45, 0xDF, 0xA3], &[0x42, 0x82, 0x88]),
        segment,
    ]
    .concat()
}

#[test]
fn a_dolby_vision_sized_removal_gets_a_two_byte_void_and_other_codecs_are_left_alone() {
    let seq = obu(1, &[0x00, 0x00, 0x00]);
    let rpu = obu(
        5,
        &[vec![4, 0xB5, 0x00, 0x3B], vec![0x5A; 160], vec![0x80]].concat(),
    );
    let av1c = [vec![0x81, 0x05, 0x4c, 0x00], seq.clone(), rpu].concat();
    let dir = tempfile::TempDir::new().unwrap();

    let path = dir.path().join("av1.mkv");
    let file = muxed(b"V_AV1", &av1c);
    std::fs::write(&path, &file).unwrap();
    assert!(trim_av1_codec_private(&path).unwrap());
    let out = std::fs::read(&path).unwrap();
    assert_eq!(out.len(), file.len());
    let private_at = out.windows(2).position(|w| w == [0x63, 0xA2]).unwrap();
    let private = read_element(&out, private_at).unwrap();
    let void = read_element(&out, private.data + private.size.unwrap() as usize).unwrap();
    assert_eq!((void.id, void.data - void.start), (u64::from(VOID), 3));
    assert_eq!(void.data + void.size.unwrap() as usize, out.len());

    let path = dir.path().join("hevc.mkv");
    let file = muxed(b"V_MPEGH/ISO/HEVC", &av1c);
    std::fs::write(&path, &file).unwrap();
    assert!(!trim_av1_codec_private(&path).unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), file);
}

use proptest::prelude::*;

fn sized_element(id: &[u8], data: &[u8], width: usize) -> Vec<u8> {
    let mut out = id.to_vec();
    write_vint(data.len() as u64, width, &mut out);
    out.extend_from_slice(data);
    out
}

proptest! {
    #[test]
    fn trimming_touches_only_the_codec_private(
        kinds in prop::collection::vec((0u8..6, prop::collection::vec(any::<u8>(), 1..300)), 0..6),
        before in prop::collection::vec(any::<u8>(), 0..50),
        after in prop::collection::vec(any::<u8>(), 0..50),
        width in 2usize..=8,
    ) {
        // Metadata types 1 and 2 stay; 3, 4 and 5 go; kind 0 is a sequence header.
        let mut av1c = vec![0x81, 0x05, 0x4c, 0x00];
        let mut kept = av1c.clone();
        for (kind, body) in &kinds {
            let o = if *kind == 0 { obu(1, body) } else { obu(5, &[vec![*kind], body.clone()].concat()) };
            if matches!(kind, 0..=2) { kept.extend_from_slice(&o); }
            av1c.extend(o);
        }
        let private = sized_element(&[0x63, 0xA2], &av1c, width);
        let entry = element(&[0xAE], &[element(&[0x86], b"V_AV1"), element(&[0xEA], &before), private.clone(), element(&[0xEB], &after)].concat());
        let segment = element(&[0x18, 0x53, 0x80, 0x67], &[element(&[0x16, 0x54, 0xAE, 0x6B], &entry), element(&[0x1F, 0x43, 0xB6, 0x75], &[0xA3, 0x80])].concat());
        let file = [element(&[0x1A, 0x45, 0xDF, 0xA3], &[0x42, 0x82, 0x88]), segment].concat();

        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("t.mkv");
        std::fs::write(&path, &file).unwrap();
        let changed = trim_av1_codec_private(&path).unwrap();
        let out = std::fs::read(&path).unwrap();

        prop_assert_eq!(out.len(), file.len());
        let at = file.windows(private.len()).position(|w| w == private.as_slice()).unwrap();
        prop_assert_eq!(&out[..at], &file[..at]);
        prop_assert_eq!(&out[at + private.len()..], &file[at + private.len()..]);
        prop_assert_eq!(changed, kept.len() != av1c.len());

        let el = read_element(&out, at).unwrap();
        prop_assert_eq!(el.id, CODEC_PRIVATE);
        let data_end = el.data + el.size.unwrap() as usize;
        prop_assert_eq!(&out[el.data..data_end], kept.as_slice());
        if changed {
            let void = read_element(&out, data_end).unwrap();
            prop_assert_eq!(void.id, u64::from(VOID));
            prop_assert_eq!(void.data + void.size.unwrap() as usize, at + private.len());
        }
    }
}

#[test]
fn vints_are_written_at_the_requested_width() {
    let mut out = Vec::new();
    write_vint(5, 2, &mut out);
    assert_eq!(out, [0x40, 0x05]);
    let el = read_element(&[0xEC, 0x40, 0x05], 0).unwrap();
    assert_eq!((el.id, el.data, el.size), (0xEC, 3, Some(5)));
    let unknown = read_element(
        &[
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ],
        0,
    )
    .unwrap();
    assert_eq!(unknown.size, None);
}
