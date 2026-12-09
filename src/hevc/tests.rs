use super::*;

fn nal(nal_type: u8, payload: &[u8]) -> Vec<u8> {
    [vec![0, 0, 0, 1, nal_type << 1, 0x01], payload.to_vec()].concat()
}

fn sei(messages: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut rbsp = Vec::new();
    for (kind, payload) in messages {
        rbsp.push(*kind);
        let mut size = payload.len();
        while size >= 255 {
            rbsp.push(0xFF);
            size -= 255;
        }
        rbsp.push(size as u8);
        rbsp.extend_from_slice(payload);
    }
    rbsp.push(0x80);
    rbsp
}

fn hdr10plus(value: u8) -> (u8, Vec<u8>) {
    (
        4,
        [&HDR10PLUS_T35_HEADER[..], &[0x01, 0x40, value]].concat(),
    )
}

#[test]
fn an_endless_run_of_ff_bytes_is_no_message() {
    let ff_bytes = (u32::MAX / 255) as usize + 16;
    assert_eq!(hdr10plus_in_sei(&vec![0xFF; ff_bytes]), None);
}

/// Reads a few bytes at a time, so NALs and start codes straddle every read.
struct Trickle<'a>(&'a [u8]);

impl Read for Trickle<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.len().min(out.len()).min(5);
        out[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Nal {
    FirstSlice(Vec<u8>),
    NextSlice(Vec<u8>),
    Prefix(Option<Vec<u8>>),
    Suffix(Option<Vec<u8>>),
    Other,
    EnhancementSlice,
}

fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

fn nal_strategy() -> impl Strategy<Value = Nal> {
    let bytes = prop::collection::vec(prop_oneof![Just(0u8), Just(3u8), any::<u8>()], 1..400);
    prop_oneof![
        bytes.clone().prop_map(Nal::FirstSlice),
        bytes.clone().prop_map(Nal::NextSlice),
        prop::option::of(bytes.clone()).prop_map(Nal::Prefix),
        prop::option::of(bytes).prop_map(Nal::Suffix),
        Just(Nal::Other),
        Just(Nal::EnhancementSlice),
    ]
}

struct Chunked<'a> {
    data: &'a [u8],
    sizes: Vec<usize>,
    i: usize,
}

impl Read for Chunked<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = self
            .data
            .len()
            .min(out.len())
            .min(self.sizes[self.i % self.sizes.len()]);
        self.i += 1;
        out[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        Ok(n)
    }
}

fn every_picture_gets_its_message(
    nals: &[(Nal, bool, usize)],
    sizes: Vec<usize>,
) -> Result<(), TestCaseError> {
    let mut stream = Vec::new();
    let mut expected: Vec<Option<Vec<u8>>> = Vec::new();
    let mut pending = None;
    for (nal, long_start, trailing_zeros) in nals {
        stream.extend_from_slice(if *long_start {
            &[0, 0, 0, 1][..]
        } else {
            &[0, 0, 1][..]
        });
        let (header, rbsp): ([u8; 2], Vec<u8>) = match nal {
            Nal::FirstSlice(b) | Nal::NextSlice(b) => {
                let first = matches!(nal, Nal::FirstSlice(_));
                if first {
                    expected.push(pending.take());
                }
                (
                    [0x02, 0x01],
                    [vec![if first { 0x80 } else { 0x00 }], b.clone(), vec![0x80]].concat(),
                )
            }
            Nal::Prefix(m) | Nal::Suffix(m) => {
                let prefix = matches!(nal, Nal::Prefix(_));
                let messages = match m {
                    Some(v) => {
                        if prefix {
                            pending = Some(v.clone());
                        } else if let Some(last) = expected.last_mut() {
                            *last = Some(v.clone());
                        }
                        vec![
                            (5, vec![0x11; 20]),
                            (4, [&HDR10PLUS_T35_HEADER[..], v].concat()),
                        ]
                    }
                    None => vec![(4, vec![0xB5, 0x00, 0x31, 0x47])],
                };
                (
                    [
                        if prefix {
                            NAL_SEI_PREFIX
                        } else {
                            NAL_SEI_SUFFIX
                        } << 1,
                        0x01,
                    ],
                    sei(&messages),
                )
            }
            Nal::Other => ([33 << 1, 0x01], vec![0x42, 0x80]),
            Nal::EnhancementSlice => ([0x02, 0x09], vec![0x80, 0x80]),
        };
        stream.extend_from_slice(&header);
        stream.extend(escape(&rbsp));
        stream.extend(std::iter::repeat_n(0u8, *trailing_zeros));
    }

    let got = hdr10plus_by_access_unit(Chunked {
        data: &stream,
        sizes,
        i: 0,
    })
    .unwrap();
    prop_assert_eq!(got, expected);
    Ok(())
}

proptest! {
    #[test]
    fn every_picture_gets_its_message_whatever_the_byte_layout(
        nals in prop::collection::vec((nal_strategy(), any::<bool>(), 0usize..3), 1..60),
        sizes in prop::collection::vec(prop_oneof![1usize..5, 1usize..5000], 1..8),
    ) {
        every_picture_gets_its_message(&nals, sizes)?;
    }

    #[test]
    fn each_frame_shows_the_last_message_in_decode_order(
        order in Just((0..40).collect::<Vec<i64>>()).prop_shuffle(),
        messages in prop::collection::vec(prop::option::of(any::<u8>()), 40),
    ) {
        let units: Vec<Option<Vec<u8>>> = messages.iter().map(|m| m.map(|b| vec![b])).collect();
        let frames = in_display_order(&shown(&order), units).unwrap();

        let mut current = None;
        let mut by_pts: Vec<(i64, Option<u8>)> = order.iter().zip(&messages).map(|(&pts, m)| {
            if m.is_some() { current = *m; }
            (pts, current)
        }).collect();
        by_pts.sort();
        for ((_, want), frame) in by_pts.iter().zip(&frames) {
            prop_assert_eq!(frame.as_ref().map(|f| f[0]), *want);
        }
    }
}

#[test]
fn a_message_of_zeros_read_one_byte_at_a_time_reaches_its_picture() {
    every_picture_gets_its_message(
        &[
            (Nal::Prefix(Some(vec![0; 4])), false, 0),
            (Nal::FirstSlice(vec![0]), false, 0),
        ],
        vec![1],
    )
    .unwrap();
}

#[test]
fn a_lone_slice_read_one_byte_at_a_time_is_one_picture() {
    every_picture_gets_its_message(&[(Nal::FirstSlice(vec![0]), false, 0)], vec![1]).unwrap();
}

#[test]
fn sei_messages_are_read_past_other_payloads_and_emulation_prevention() {
    let other_t35 = (4, vec![0xB5, 0x00, 0x31, 0x47, 0x41]);
    let long = (5, vec![0x11; 300]);
    let needs_escape = (
        4,
        [&HDR10PLUS_T35_HEADER[..], &[0x01, 0x00, 0x00, 0x03, 9]].concat(),
    );
    let raw = sei(&[other_t35, long, needs_escape]);
    let with_epb: Vec<u8> = raw
        .iter()
        .flat_map(|&b| if b == 3 { vec![3, 3] } else { vec![b] })
        .collect();

    assert_eq!(
        hdr10plus_in_sei(&with_epb),
        Some(vec![0x01, 0x00, 0x00, 0x03, 9])
    );
    assert_eq!(hdr10plus_in_sei(&sei(&[(5, vec![1, 2])])), None);
}

#[test]
fn messages_go_to_the_picture_they_precede_or_follow() {
    let slice = |first: bool| {
        nal(
            1,
            &[if first { 0x80 } else { 0x00 }, 0xAA, 0x00, 0x00, 0x00],
        )
    };
    let stream = [
        nal(32, &[0x0C]),
        nal(33, &[0x01]),
        nal(34, &[0x02]),
        nal(NAL_SEI_PREFIX, &sei(&[hdr10plus(1)])),
        slice(true),
        slice(false),
        slice(true),
        slice(true),
        nal(NAL_SEI_SUFFIX, &sei(&[hdr10plus(3)])),
        // An enhancement layer picture is not a picture of its own.
        [vec![0, 0, 1, 0x02, 0x09], vec![0x80]].concat(),
    ]
    .concat();

    let units = hdr10plus_by_access_unit(Trickle(&stream)).unwrap();
    let values: Vec<Option<u8>> = units.iter().map(|u| u.as_ref().map(|m| m[2])).collect();
    assert_eq!(values, [Some(1), None, Some(3)]);
}

#[test]
fn values_carry_on_in_decode_order_not_display_order() {
    // Decode order I0 P4 B2 B1 B3 I5, with a new message on P4 only.
    let units = vec![Some(vec![10]), Some(vec![40]), None, None, None, None];
    let frames = in_display_order(&shown(&[0, 4, 2, 1, 3, 5]), units).unwrap();
    let values: Vec<Option<u8>> = frames.iter().map(|f| f.as_ref().map(|m| m[0])).collect();
    assert_eq!(
        values,
        [Some(10), Some(40), Some(40), Some(40), Some(40), Some(40)]
    );

    assert!(in_display_order(&shown(&[0]), vec![None, None]).is_err());
    assert!(
        in_display_order(
            &[Packet {
                pts: None,
                flags: String::new()
            }],
            vec![None]
        )
        .is_err()
    );
}

fn shown(pts: &[i64]) -> Vec<Packet> {
    pts.iter()
        .map(|&p| Packet {
            pts: Some(p),
            flags: "___".into(),
        })
        .collect()
}

#[test]
fn a_picture_an_edit_list_discards_passes_its_message_on_but_is_no_frame() {
    // Cut mid-GOP: I0 and B1 are decoded only to reach B2.
    let mut packets = shown(&[0, 3, 1, 2, 4]);
    packets[0].flags = "KD_".into();
    packets[2].flags = "_D_".into();
    let units = vec![Some(vec![10]), None, Some(vec![20]), None, Some(vec![40])];
    let frames = in_display_order(&packets, units).unwrap();
    let values: Vec<Option<u8>> = frames.iter().map(|f| f.as_ref().map(|m| m[0])).collect();
    assert_eq!(values, [Some(20), Some(10), Some(40)]);
}

#[test]
fn the_cache_round_trips_and_shares_repeated_messages() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("hdr10plus.json");
    let a: Arc<[u8]> = Arc::from(vec![1u8, 2, 3]);
    let b: Arc<[u8]> = Arc::from(vec![0xFFu8]);
    let frames = vec![None, Some(a.clone()), Some(a), Some(b.clone()), Some(b)];

    save(&frames, &path).unwrap();
    let raw: Cache = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(raw.messages, ["010203", "ff"]);
    assert_eq!(load(&path).unwrap(), frames);
}
