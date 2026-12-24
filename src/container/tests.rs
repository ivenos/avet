use super::*;

const CUT: Option<Unfinished> = Some(Unfinished::Short);

fn check(bytes: &[u8]) -> Option<Unfinished> {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("video");
    std::fs::write(&path, bytes).unwrap();
    unfinished(&path).unwrap()
}

fn matroska(segment_size: &[u8], body: usize) -> Vec<u8> {
    [
        vec![0x1A, 0x45, 0xDF, 0xA3, 0x83, 0x42, 0x82, 0x88],
        vec![0x18, 0x53, 0x80, 0x67],
        segment_size.to_vec(),
        vec![0xEC; body],
    ]
    .concat()
}

fn mp4_box(kind: &[u8; 4], body: usize) -> Vec<u8> {
    [
        &((body + 8) as u32).to_be_bytes()[..],
        kind,
        &vec![7u8; body],
    ]
    .concat()
}

fn riff(form: &[u8; 4], body: usize) -> Vec<u8> {
    [
        b"RIFF",
        &((body + 4) as u32).to_le_bytes()[..],
        form,
        &vec![7u8; body],
    ]
    .concat()
}

#[test]
fn matroska_that_stops_before_its_segment_size_is_unfinished() {
    let size = [0x01, 0, 0, 0, 0, 0, 0, 100];
    let whole = matroska(&size, 100);
    assert_eq!(check(&whole), None);
    assert_eq!(check(&whole[..whole.len() - 1]), CUT);

    let streamed = matroska(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 100);
    assert_eq!(check(&streamed[..60]), None);
}

#[test]
fn mp4_cut_inside_its_media_or_index_box_is_unfinished() {
    let whole = [
        mp4_box(b"ftyp", 16),
        mp4_box(b"moov", 200),
        mp4_box(b"mdat", 5000),
    ]
    .concat();
    assert_eq!(check(&whole), None);
    assert_eq!(check(&whole[..3000]), CUT);
    assert_eq!(check(&whole[..100]), CUT);

    let fragments = [
        mp4_box(b"ftyp", 16),
        mp4_box(b"moov", 50),
        mp4_box(b"moof", 40),
        mp4_box(b"mdat", 900),
    ]
    .concat();
    assert_eq!(check(&fragments[..100]), CUT);
    assert_eq!(check(&fragments[..150]), CUT);

    let large = [
        mp4_box(b"ftyp", 16),
        vec![0, 0, 0, 1],
        b"mdat".to_vec(),
        5016u64.to_be_bytes().to_vec(),
        vec![7u8; 1000],
    ]
    .concat();
    assert_eq!(check(&large), CUT);
}

#[test]
fn bytes_after_the_last_mp4_box_or_another_format_are_no_copy_in_progress() {
    let junk = [
        mp4_box(b"ftyp", 16),
        mp4_box(b"mdat", 500),
        b"\xFF\xFF\xFF\xFFjunk".to_vec(),
    ]
    .concat();
    assert_eq!(check(&junk), None);
    let to_the_end = [
        mp4_box(b"ftyp", 16),
        vec![0, 0, 0, 0],
        b"mdat".to_vec(),
        vec![7; 500],
    ]
    .concat();
    assert_eq!(check(&to_the_end), None);

    let ts: Vec<u8> = (0..20)
        .flat_map(|_| [vec![0x47], vec![0x11; 187]].concat())
        .collect();
    assert_eq!(check(&ts), None);
}

#[test]
fn avi_cut_inside_any_of_its_riff_chunks_is_unfinished() {
    let whole = [riff(b"AVI ", 301), vec![0], riff(b"AVIX", 400)].concat();
    assert_eq!(check(&whole), None);
    assert_eq!(check(&whole[..whole.len() - 1]), CUT);
    assert_eq!(check(&whole[..200]), CUT);

    let streamed = [b"RIFF".as_slice(), &[0xFF; 4], b"AVI ", &[7u8; 300]].concat();
    assert_eq!(check(&streamed), None);
}

#[test]
fn a_tail_of_zeros_as_a_copier_that_sets_the_size_first_leaves_is_unfinished() {
    let data = [vec![0x47; 1000], vec![0; ZEROS]].concat();
    assert_eq!(check(&data), Some(Unfinished::Zeros));
    assert_eq!(check(&data[..data.len() - 1]), None);
    assert_eq!(check(&[vec![0x47; 1000], vec![0; 60]].concat()), None);
}

#[test]
fn a_sparse_file_with_a_gap_is_unfinished() {
    use std::io::Write;
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("video");
    let mut f = std::fs::File::create(&path).unwrap();
    f.set_len(1 << 20).unwrap();
    f.seek(SeekFrom::End(-4096)).unwrap();
    f.write_all(&[0x47; 4096]).unwrap();
    assert_eq!(unfinished(&path).unwrap(), Some(Unfinished::Gaps));
}

fn zeros_in(bytes: &[u8]) -> bool {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("video");
    std::fs::write(&path, bytes).unwrap();
    zeros_in_data(&path).unwrap()
}

fn zeroed_from(mut bytes: Vec<u8>, from: usize) -> Vec<u8> {
    bytes[from..].fill(0);
    bytes
}

fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
    [id, &[0x01], &(body.len() as u64).to_be_bytes()[1..], body].concat()
}

fn mkv(segment: &[u8], after: usize) -> Vec<u8> {
    [
        &[0x1A, 0x45, 0xDF, 0xA3, 0x83, 0x42, 0x82, 0x88][..],
        &element(&[0x18, 0x53, 0x80, 0x67], segment),
        &vec![0; after],
    ]
    .concat()
}

fn clusters(count: usize) -> Vec<u8> {
    let blocks = element(&[0xA3], &[7; 4096]).repeat(20);
    element(&[0x1F, 0x43, 0xB6, 0x75], &blocks).repeat(count)
}

#[test]
fn zeros_where_a_matroska_cluster_or_block_should_start_mark_a_cut_copy() {
    let whole = mkv(&clusters(4), 0);
    assert!(!zeros_in(&whole));
    let len = whole.len();
    assert!(zeros_in(&zeroed_from(whole.clone(), len / 2)));
    assert!(zeros_in(&zeroed_from(whole, len - 70_000)));
}

#[test]
fn zeros_in_matroska_padding_silence_or_after_the_segment_are_data() {
    let void = [clusters(4), element(&[0xEC], &[0; 100_000])].concat();
    assert!(!zeros_in(&mkv(&void, 0)));
    assert!(!zeros_in(&mkv(&clusters(4), 100_000)));
    let silence = element(
        &[0xA3],
        &[[0x81, 0, 0, 0x80].as_slice(), &[0; 100_000]].concat(),
    );
    let last = element(&[0x1F, 0x43, 0xB6, 0x75], &silence);
    assert!(!zeros_in(&mkv(&[clusters(4), last].concat(), 0)));
}

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat()
}

fn trak(handler: &[u8; 4], chunks: &[u32]) -> Vec<u8> {
    let hdlr = bx(b"hdlr", &[&[0; 8][..], handler, &[0; 12]].concat());
    let offsets: Vec<u8> = chunks.iter().flat_map(|c| c.to_be_bytes()).collect();
    let stco = bx(
        b"stco",
        &[
            &[0, 0, 0, 0][..],
            &(chunks.len() as u32).to_be_bytes(),
            &offsets,
        ]
        .concat(),
    );
    let minf = bx(b"minf", &bx(b"stbl", &stco));
    bx(b"trak", &bx(b"mdia", &[hdlr, minf].concat()))
}

fn faststart() -> (Vec<u8>, usize) {
    let ftyp = bx(b"ftyp", &[7; 16]);
    let moov_len = bx(
        b"moov",
        &[trak(b"soun", &[0]), trak(b"vide", &[0])].concat(),
    )
    .len();
    let video = ftyp.len() + moov_len + 8 + 50_000;
    let moov = bx(
        b"moov",
        &[
            trak(b"soun", &[video as u32 + 9_000]),
            trak(b"vide", &[video as u32]),
        ]
        .concat(),
    );
    let mdat = bx(
        b"mdat",
        &[vec![5; 50_000], vec![7; 4_000], vec![0; 100_000]].concat(),
    );
    ([ftyp, moov, mdat].concat(), video)
}

#[test]
fn a_zeroed_box_header_or_last_video_chunk_marks_a_cut_mp4() {
    let (whole, video) = faststart();
    assert!(zeros_in(&zeroed_from(whole, video - 1_000)));

    let moov_last = [
        bx(b"ftyp", &[7; 16]),
        bx(b"mdat", &[7; 150_000]),
        bx(b"moov", &trak(b"vide", &[40])),
    ]
    .concat();
    assert!(!zeros_in(&moov_last));
    assert!(zeros_in(&zeroed_from(moov_last, 70_000)));

    let stbl = [
        bx(b"stsz", &[7; 100_000]),
        bx(b"stco", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 40]),
    ]
    .concat();
    let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &bx(b"stbl", &stbl))));
    let big_moov = [
        bx(b"ftyp", &[7; 16]),
        bx(b"mdat", &[7; 1_000]),
        bx(b"moov", &trak),
    ]
    .concat();
    assert!(!zeros_in(&big_moov));
    let len = big_moov.len();
    assert!(zeros_in(&zeroed_from(big_moov, len - 66_000)));
}

#[test]
fn zeros_in_mp4_padding_or_in_audio_after_the_last_video_chunk_are_data() {
    let (whole, _) = faststart();
    assert!(!zeros_in(&whole));
    let padded = [
        bx(b"ftyp", &[7; 16]),
        bx(b"mdat", &[7; 50_000]),
        bx(b"free", &[0; 100_000]),
    ]
    .concat();
    assert!(!zeros_in(&padded));
}

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [id, &(body.len() as u32).to_le_bytes()[..], body].concat()
}

fn movi() -> Vec<u8> {
    let movi = [b"movi".as_slice(), &chunk(b"00dc", &[7; 4_000]).repeat(40)].concat();
    chunk(b"LIST", &movi)
}

fn avi(tail: &[u8]) -> Vec<u8> {
    let body = [
        b"AVI ".as_slice(),
        &chunk(b"LIST", &[b"hdrl".as_slice(), &[7; 100]].concat()),
        &movi(),
        &chunk(b"idx1", &[7; 640]),
        tail,
    ]
    .concat();
    chunk(b"RIFF", &body)
}

#[test]
fn zeros_where_avi_chunks_should_start_mark_a_cut_copy_and_junk_is_padding() {
    let whole = avi(&[]);
    assert!(!zeros_in(&whole));
    let len = whole.len();
    assert!(zeros_in(&zeroed_from(whole, len / 2)));
    assert!(!zeros_in(&avi(&chunk(b"JUNK", &[0; 100_000]))));
    let extended = [
        avi(&[]),
        chunk(b"RIFF", &[b"AVIX".as_slice(), &movi()].concat()),
    ]
    .concat();
    assert!(!zeros_in(&extended));
    let len = extended.len();
    assert!(zeros_in(&zeroed_from(extended, len - 70_000)));
}

#[test]
fn a_transport_stream_never_ends_in_zeros_and_an_unknown_format_is_taken() {
    let packet = [&[0x47][..], &[7; 187]].concat();
    let ts = packet.repeat(1_000);
    assert!(zeros_in(&zeroed_from(ts, 100_000)));
    let m2ts = [&[0, 0, 0, 0][..], &packet].concat().repeat(1_000);
    assert!(zeros_in(&zeroed_from(m2ts, 100_000)));
    assert!(!zeros_in(&zeroed_from(vec![7; 200_000], 100_000)));
}

fn sparse(bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
    use std::os::unix::fs::FileExt;
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("video");
    let f = File::create(&path).unwrap();
    f.set_len(bytes.len() as u64).unwrap();
    for (i, page) in bytes.chunks(4096).enumerate() {
        if page.iter().any(|&b| b != 0) {
            f.write_all_at(page, i as u64 * 4096).unwrap();
        }
    }
    (dir, path)
}

fn gaps_in(bytes: &[u8]) -> bool {
    let (_dir, path) = sparse(bytes);
    assert_eq!(unfinished(&path).unwrap(), Some(Unfinished::Gaps));
    zeros_in_data(&path).unwrap()
}

fn zeroed(mut bytes: Vec<u8>, range: std::ops::Range<usize>) -> Vec<u8> {
    bytes[range].fill(0);
    bytes
}

#[test]
fn gaps_of_a_sparse_matroska_copy_count_like_zeros() {
    let silence = element(
        &[0xA3],
        &[[0x81, 0, 0, 0x80].as_slice(), &[0; 100_000]].concat(),
    );
    let quiet = element(&[0x1F, 0x43, 0xB6, 0x75], &silence);
    let whole = mkv(&[clusters(2), quiet, clusters(2)].concat(), 0);
    assert!(!gaps_in(&whole));
    assert!(gaps_in(&zeroed(whole, 16_384..49_152)));
}

#[test]
fn a_sparse_copy_that_stops_before_its_segment_size_is_cut_short() {
    let silence = element(
        &[0xA3],
        &[[0x81, 0, 0, 0x80].as_slice(), &[0; 100_000]].concat(),
    );
    let quiet = element(&[0x1F, 0x43, 0xB6, 0x75], &silence);
    let whole = mkv(&[clusters(2), quiet, clusters(2)].concat(), 0);
    let (_dir, cut) = sparse(&whole[..whole.len() - 50_000]);
    assert_eq!(unfinished(&cut).unwrap(), CUT);
}

#[test]
fn a_gap_where_an_mp4_video_chunk_starts_marks_a_cut_copy() {
    let ftyp = bx(b"ftyp", &[7; 16]);
    let mdat = bx(b"mdat", &[5; 120_000]);
    let start = (ftyp.len() + 8) as u32;
    let moov = bx(
        b"moov",
        &trak(b"vide", &[start, start + 40_000, start + 80_000]),
    );
    let whole = [ftyp, mdat, moov].concat();
    assert!(!zeros_in(&whole));
    assert!(gaps_in(&zeroed(whole, 36_864..45_056)));
}

#[test]
fn a_gap_in_avi_junk_is_padding() {
    let extended = [
        avi(&chunk(b"JUNK", &[0; 100_000])),
        chunk(b"RIFF", &[b"AVIX".as_slice(), &movi()].concat()),
    ]
    .concat();
    assert!(!gaps_in(&extended));
}

fn tracks(codec: &[u8]) -> Vec<u8> {
    let entry = [element(&[0xD7], &[1]), element(&[0x86], codec)].concat();
    element(&[0x16, 0x54, 0xAE, 0x6B], &element(&[0xAE], &entry))
}

#[test]
fn a_gap_inside_an_h264_or_hevc_frame_of_a_matroska_marks_a_cut_copy() {
    let frame = |fill: u8| [&[0x81, 0, 0, 0x80][..], &[fill; 100_000]].concat();
    let cluster = |id: &[u8], block: &[u8]| {
        let block = element(id, block);
        element(&[0x1F, 0x43, 0xB6, 0x75], &block)
    };
    let group = element(&[0xA1], &frame(7));
    for (codec, cut) in [
        (&b"V_MPEG4/ISO/AVC"[..], true),
        (b"V_MPEGH/ISO/HEVC", true),
        (b"V_MPEG2", false),
        (b"A_PCM/INT/LIT", false),
    ] {
        for body in [cluster(&[0xA3], &frame(7)), cluster(&[0xA0], &group)] {
            let whole = mkv(&[tracks(codec), body, clusters(1)].concat(), 0);
            assert!(!zeros_in(&whole));
            assert_eq!(gaps_in(&zeroed(whole, 16_384..49_152)), cut);
        }
    }
}

#[test]
fn a_gap_inside_an_h264_or_hevc_chunk_of_an_mp4_marks_a_cut_copy() {
    let film = |codec: &[u8; 4]| {
        let ftyp = bx(b"ftyp", &[7; 16]);
        let start = (ftyp.len() + 8) as u32;
        let mdat = [vec![5; 80_000], vec![0; 40_000], vec![5; 40_000]].concat();
        let table =
            |values: &[u32]| -> Vec<u8> { values.iter().flat_map(|v| v.to_be_bytes()).collect() };
        let stbl = [
            bx(
                b"stsd",
                &[&table(&[0, 1, 16]), &codec[..], &[0; 8]].concat(),
            ),
            bx(b"stsc", &table(&[0, 2, 1, 2, 1, 3, 1, 1])),
            bx(
                b"stsz",
                &table(&[0, 0, 5, 20_000, 20_000, 20_000, 20_000, 40_000]),
            ),
            bx(
                b"stco",
                &table(&[0, 3, start, start + 40_000, start + 120_000]),
            ),
        ]
        .concat();
        let hdlr = bx(b"hdlr", &[&[0; 8][..], b"vide", &[0; 12]].concat());
        let minf = bx(b"minf", &bx(b"stbl", &stbl));
        let trak = bx(b"trak", &bx(b"mdia", &[hdlr, minf].concat()));
        [ftyp, bx(b"mdat", &mdat), bx(b"moov", &trak)].concat()
    };
    assert!(!gaps_in(&film(b"hvc1")));
    assert!(gaps_in(&zeroed(film(b"hvc1"), 49_152..65_536)));
    assert!(gaps_in(&zeroed(film(b"avc1"), 126_976..131_072)));
    assert!(!gaps_in(&zeroed(film(b"mp4v"), 49_152..65_536)));
}
