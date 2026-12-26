use super::*;

#[test]
fn only_the_second_of_two_opposite_fields_completes_a_frame() {
    const TOP: ffi::AVPictureStructure = ffi::AV_PICTURE_STRUCTURE_TOP_FIELD;
    const BOTTOM: ffi::AVPictureStructure = ffi::AV_PICTURE_STRUCTURE_BOTTOM_FIELD;
    const FRAME: ffi::AVPictureStructure = ffi::AV_PICTURE_STRUCTURE_FRAME;

    let second = |fields: &[ffi::AVPictureStructure]| {
        let mut open = ffi::AV_PICTURE_STRUCTURE_UNKNOWN;
        fields
            .iter()
            .map(|&f| completes_frame(&mut open, f))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        second(&[TOP, BOTTOM, TOP, BOTTOM]),
        [false, true, false, true]
    );
    assert_eq!(
        second(&[BOTTOM, TOP, TOP, BOTTOM]),
        [false, true, false, true]
    );
    assert_eq!(second(&[TOP, TOP, BOTTOM]), [false, false, true]);
    assert_eq!(
        second(&[TOP, FRAME, BOTTOM, TOP]),
        [false, false, false, true]
    );
}

#[test]
fn the_size_of_every_packet_is_noted() {
    let ivf = include_bytes!("../../grain/tests/resized.ivf");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("resized.ivf");
    std::fs::write(&path, ivf).unwrap();
    let mut sizes = Vec::new();
    let mut at = 32;
    while at < ivf.len() {
        let size = u32::from_le_bytes(ivf[at..at + 4].try_into().unwrap());
        sizes.push(u64::from(size));
        at += 12 + size as usize;
    }
    let index = Index::build(&path, |_, _| ControlFlow::Continue(())).unwrap();
    let noted: Vec<u64> = index.packets().iter().map(|p| p.size).collect();
    assert_eq!(noted, sizes);
    assert_eq!(sizes.len(), 6);
}
