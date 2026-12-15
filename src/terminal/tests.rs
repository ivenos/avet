use super::*;

fn screen_with(lines: usize, width: usize) -> Screen {
    Screen {
        on: true,
        block: vec!["x".repeat(width); lines],
        width,
        tty: None,
    }
}

#[test]
fn the_block_is_left_by_as_many_rows_as_it_fills_after_a_resize() {
    let screen = screen_with(3, 99);
    assert_eq!(screen.rows(100), 3);
    assert_eq!(screen.rows(240), 3);
    assert_eq!(screen.rows(99), 3);
    assert_eq!(screen.rows(98), 6);
    assert_eq!(screen.rows(40), 9);
    assert_eq!(screen.rows(0), 297);
    assert_eq!(screen.rewind(98), "\x1b[6A\r");
}

#[test]
fn nothing_drawn_yet_moves_the_cursor_nowhere() {
    assert_eq!(screen_with(0, 0).rewind(80), "");
    assert_eq!(screen_with(0, 99).rewind(80), "");
}

#[test]
fn a_block_clears_what_was_drawn_before_it() {
    assert_eq!(
        block_text(&["one".into(), "two".into()]),
        "one\x1b[K\ntwo\x1b[K\n\x1b[J"
    );
    assert_eq!(block_text(&[]), "\x1b[J");
}

#[test]
fn a_log_line_goes_above_the_block_and_the_block_is_drawn_again_below_it() {
    assert_eq!(
        screen_with(2, 3).log_text(80, "INFO done\n"),
        "\x1b[2A\r\x1b[JINFO done\nxxx\x1b[K\nxxx\x1b[K\n\x1b[J"
    );
    assert_eq!(
        screen_with(0, 0).log_text(80, "INFO started\n"),
        "\x1b[JINFO started\n\x1b[J"
    );
}
