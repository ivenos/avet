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
