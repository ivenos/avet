use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::status::Snapshot;
use crate::view;

struct Screen {
    on: bool,
    block: Vec<String>,
    width: usize,
    tty: Option<Tty>,
}

static SCREEN: Mutex<Screen> = Mutex::new(Screen {
    on: false,
    block: Vec::new(),
    width: 0,
    tty: None,
});

fn screen() -> MutexGuard<'static, Screen> {
    SCREEN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn size() -> (usize, usize) {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let known = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) } == 0;
    if known && size.ws_col > 0 && size.ws_row > 0 {
        (size.ws_col.into(), size.ws_row.into())
    } else {
        (80, 24)
    }
}

struct Tty(libc::termios);

impl Tty {
    fn change(edit: impl FnOnce(&mut libc::termios)) -> Option<Self> {
        // tcsetattr from a background process group stops the process with SIGTTOU.
        if unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) != libc::getpgrp() } {
            return None;
        }
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut saved) } != 0 {
            return None;
        }
        let mut changed = saved;
        edit(&mut changed);
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &changed) };
        Some(Tty(saved))
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &self.0) };
    }
}

impl Screen {
    /// Most terminals wrap the lines already drawn again when their width changes.
    fn rows(&self, columns: usize) -> usize {
        self.block.len() * self.width.div_ceil(columns.max(1)).max(1)
    }

    fn rewind(&self, columns: usize) -> String {
        match self.rows(columns) {
            0 => String::new(),
            rows => format!("\x1b[{rows}A\r"),
        }
    }

    fn log_text(&self, columns: usize, log: &str) -> String {
        format!(
            "{}\x1b[J{log}{}",
            self.rewind(columns),
            block_text(&self.block)
        )
    }
}

fn block_text(lines: &[String]) -> String {
    let mut text: String = lines.iter().map(|line| format!("{line}\x1b[K\n")).collect();
    text.push_str("\x1b[J");
    text
}

fn print(text: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()
}

pub struct LogWriter;

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let screen = screen();
        if !screen.on {
            std::io::stdout().write_all(buf)?;
            return Ok(buf.len());
        }
        let (columns, _) = size();
        print(&screen.log_text(columns, &String::from_utf8_lossy(buf)))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogWriter {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> LogWriter {
        LogWriter
    }
}

pub fn open() {
    let mut screen = screen();
    screen.on = true;
    screen.tty = Tty::change(|tty| tty.c_lflag &= !libc::ECHO);
    let _ = print("\x1b[?25l");
}

pub fn close() {
    let mut screen = screen();
    if !screen.on {
        return;
    }
    let (columns, _) = size();
    let _ = print(&format!("{}\x1b[J\x1b[?25h", screen.rewind(columns)));
    screen.on = false;
    screen.block.clear();
    screen.tty = None;
}

pub fn draw(snapshot: &Snapshot) {
    let mut screen = screen();
    if !screen.on {
        return;
    }
    let (columns, rows) = size();
    let block = view::render(snapshot, columns, rows.saturating_sub(1), true);
    let _ = print(&format!("{}{}", screen.rewind(columns), block_text(&block)));
    screen.block = block;
    screen.width = columns.min(view::MAX_WIDTH).saturating_sub(1);
}

fn quit_pressed(keys: bool) -> bool {
    const WAIT: Duration = Duration::from_millis(500);
    let started = Instant::now();
    let mut buf = [0u8; 16];
    let read = if keys {
        std::io::stdin().read(&mut buf).unwrap_or(0)
    } else {
        0
    };
    // A closed terminal reads as nothing at once, a quiet one after VTIME.
    if read == 0 {
        std::thread::sleep(WAIT.saturating_sub(started.elapsed()));
    }
    buf[..read].iter().any(|key| matches!(key, b'q' | b'Q' | 3))
}

pub fn watch(first: Snapshot, mut next: impl FnMut() -> Option<Snapshot>) -> bool {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        let _ = signal_hook::flag::register(signal, Arc::clone(&stop));
    }
    let tty = Tty::change(|tty| {
        tty.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
        tty.c_cc[libc::VMIN] = 0;
        tty.c_cc[libc::VTIME] = 5;
    });
    let _ = print("\x1b[?1049h\x1b[?25l");
    let mut snapshot = Some(first);
    while let Some(shown) = &snapshot {
        let (columns, rows) = size();
        let lines = view::render(shown, columns, rows.saturating_sub(2), true);
        let frame: String = lines.iter().map(|line| format!("{line}\x1b[K\n")).collect();
        let _ = print(&format!("\x1b[H{frame}{}\x1b[K\x1b[J", view::hint(true)));
        if quit_pressed(tty.is_some()) || stop.load(Ordering::Relaxed) {
            break;
        }
        snapshot = next();
    }
    let _ = print("\x1b[?25h\x1b[?1049l");
    snapshot.is_some()
}

#[cfg(test)]
mod tests {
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
}
