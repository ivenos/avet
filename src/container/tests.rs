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
