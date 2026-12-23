use super::*;

#[test]
fn a_rounded_average_becomes_the_rate_it_stands_for() {
    assert_eq!(common_frame_rate((1_000_000, 41_708)), (24_000, 1001));
    assert_eq!(common_frame_rate((1_000_000, 41_666)), (24, 1));
    assert_eq!(common_frame_rate((1_000_000, 40_000)), (25, 1));
    assert_eq!(common_frame_rate((1_000_000, 16_683)), (60_000, 1001));
    assert_eq!(common_frame_rate((1_000_000, 31_227)), (1_000_000, 31_227));
}
