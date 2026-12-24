use super::super::error::END_OF_FILE;
use super::*;

#[test]
fn a_failed_read_is_an_error_even_where_the_demuxer_goes_on() {
    assert!(has_packet(0, 0).unwrap());
    assert!(!has_packet(END_OF_FILE, 0).unwrap());
    assert!(!has_packet(-i32::from_le_bytes(*b"INDA"), 0).unwrap());
    for errno in [libc::EIO, libc::EHOSTDOWN, libc::ENOTCONN, libc::EREMOTEIO] {
        assert!(has_packet(0, -errno).is_err());
        assert!(has_packet(END_OF_FILE, -errno).is_err());
    }
    assert!(has_packet(-libc::ENOMEM, 0).is_err());
}
