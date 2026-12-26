use crate::status::{Finished, JobView, Queued, Snapshot, WorkerView};
use unicode_width::UnicodeWidthChar;

type Rgb = (u8, u8, u8);

const MAGENTA: Rgb = (0xDC, 0x4D, 0x80);
const ORANGE: Rgb = (0xF3, 0x93, 0x18);
const GREEN: Rgb = (0x12, 0xB1, 0x7D);
const YELLOW: Rgb = (0xF5, 0xC2, 0x11);
const RED: Rgb = (0xE0, 0x5A, 0x5A);
const GRAY: Rgb = (0x80, 0x80, 0x88);
const DARK: Rgb = (0x3C, 0x3C, 0x44);

pub const MAX_WIDTH: usize = 100;
const LISTED: usize = 5;

#[derive(Clone, Copy, Default, PartialEq)]
struct Style {
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    bold: bool,
}

type Span = (Style, String);

fn plain(text: impl Into<String>) -> Span {
    (Style::default(), text.into())
}

fn bold(text: impl Into<String>) -> Span {
    let style = Style {
        bold: true,
        ..Style::default()
    };
    (style, text.into())
}

fn fg(color: Rgb, text: impl Into<String>) -> Span {
    let style = Style {
        fg: Some(color),
        ..Style::default()
    };
    (style, text.into())
}

fn gray(text: impl Into<String>) -> Span {
    fg(GRAY, text)
}

#[derive(Clone, Default)]
struct Line(Vec<Span>);

impl Line {
    fn of(spans: impl IntoIterator<Item = Span>) -> Self {
        Line(spans.into_iter().collect())
    }

    fn width(&self) -> usize {
        self.0.iter().map(|(_, text)| width(text)).sum()
    }

    fn add(mut self, other: Line) -> Self {
        self.0.extend(other.0);
        self
    }

    fn fit(self, max: usize) -> Self {
        if self.width() <= max {
            return self;
        }
        let mut room = max.saturating_sub(1);
        let mut spans = Vec::new();
        for (style, text) in self.0 {
            let mut kept = String::new();
            for c in text.chars() {
                if char_width(c) > room {
                    break;
                }
                room -= char_width(c);
                kept.push(c);
            }
            let cut = kept.len() < text.len();
            spans.push((style, kept));
            if cut {
                break;
            }
        }
        if max > 0 {
            spans.push(plain("…"));
        }
        Line(spans)
    }

    fn pad(mut self, to: usize) -> Self {
        let missing = to.saturating_sub(self.width());
        self.0.push(plain(" ".repeat(missing)));
        self
    }

    fn paint(&self, color: bool) -> String {
        let mut out = String::new();
        for (style, text) in &self.0 {
            if !color || *style == Style::default() {
                out.push_str(text);
                continue;
            }
            if style.bold {
                out.push_str("\x1b[1m");
            }
            if let Some((r, g, b)) = style.fg {
                out.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
            }
            if let Some((r, g, b)) = style.bg {
                out.push_str(&format!("\x1b[48;2;{r};{g};{b}m"));
            }
            out.push_str(text);
            out.push_str("\x1b[0m");
        }
        out
    }
}

fn width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

fn char_width(c: char) -> usize {
    UnicodeWidthChar::width(c).unwrap_or(0)
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb < 1000.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.1} GB", mb / 1000.0)
    }
}

fn duration(secs: u64) -> String {
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, _) => format!("{h}h {m:02}m"),
    }
}

fn gradient(t: f64) -> Rgb {
    let mix = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as u8;
    (
        mix(MAGENTA.0, ORANGE.0),
        mix(MAGENTA.1, ORANGE.1),
        mix(MAGENTA.2, ORANGE.2),
    )
}

fn block_bar(cells: usize, done: f64, color: bool) -> Line {
    const EIGHTHS: [&str; 8] = [" ", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
    let filled = done.clamp(0.0, 1.0) * cells as f64;
    let full = filled as usize;
    let rest = ((filled - full as f64) * 8.0) as usize;
    Line::of((0..cells).map(|i| {
        let shade = gradient(i as f64 / cells.saturating_sub(1).max(1) as f64);
        if i < full {
            fg(shade, "█")
        } else if i == full && rest > 0 {
            let style = Style {
                fg: Some(shade),
                bg: Some(DARK),
                bold: false,
            };
            (style, EIGHTHS[rest].to_string())
        } else {
            fg(DARK, if color { "█" } else { "░" })
        }
    }))
}

fn line_gauge(cells: usize, done: f64, color: bool) -> Line {
    let filled = done.clamp(0.0, 1.0) * cells as f64;
    let full = filled as usize;
    Line::of((0..cells).map(|i| {
        let shade = gradient(i as f64 / cells.saturating_sub(1).max(1) as f64);
        if i < full {
            fg(shade, "━")
        } else if i == full && filled - full as f64 >= 0.5 {
            fg(shade, "╸")
        } else {
            fg(DARK, if color { "━" } else { "─" })
        }
    }))
}

fn spread(left: Line, right: Line, width: usize) -> Line {
    let wanted = left.width().min(12);
    let right = if right.width() + 1 + wanted > width {
        Line::default()
    } else {
        right
    };
    let left = left.fit(width.saturating_sub(right.width() + 1));
    let gap = width.saturating_sub(left.width() + right.width());
    left.add(Line::of([plain(" ".repeat(gap))])).add(right)
}

fn boxed(title: Line, right: Line, body: Vec<Line>, width: usize) -> Vec<Line> {
    if width < 4 {
        return Vec::new();
    }
    let inner = width - 4;
    let edge = |text: String| Line::of([fg(DARK, text)]);
    let title = title.fit(width.saturating_sub(6));
    let top = if right.width() > 0 && width >= 9 + title.width() + right.width() {
        let fill = width - 8 - title.width() - right.width();
        edge("╭─ ".into())
            .add(title)
            .add(edge(format!(" {} ", "─".repeat(fill))))
            .add(right)
            .add(edge(" ─╮".into()))
    } else if title.width() > 0 {
        let fill = width - 5 - title.width();
        edge("╭─ ".into())
            .add(title)
            .add(edge(format!(" {}╮", "─".repeat(fill))))
    } else {
        edge(format!("╭{}╮", "─".repeat(width - 2)))
    };
    let mut lines = vec![top];
    for line in body {
        lines.push(
            edge("│ ".into())
                .add(line.fit(inner).pad(inner))
                .add(edge(" │".into())),
        );
    }
    lines.push(edge(format!("╰{}╯", "─".repeat(width - 2))));
    lines
}

fn stepper(job: &JobView) -> Line {
    let mut line = Line::default();
    for (i, step) in job.steps.iter().enumerate() {
        if i > 0 {
            line.0.push(plain("   "));
        }
        line.0.extend(match i.cmp(&job.step) {
            std::cmp::Ordering::Less => [fg(GREEN, "✓ "), gray(step)],
            std::cmp::Ordering::Equal => [fg(ORANGE, "● "), bold(step)],
            std::cmp::Ordering::Greater => [fg(DARK, "○ "), gray(step)],
        });
    }
    line
}

fn stats(job: &JobView) -> Line {
    if job.chunks == 0 {
        return Line::of([gray(clean(&job.activity))]);
    }
    let mut parts = vec![vec![
        gray("chunk "),
        bold(job.chunks_done.to_string()),
        gray(format!("/{}", job.chunks)),
    ]];
    if job.fps > 0.0 {
        parts.push(vec![bold(format!("{:.1}", job.fps)), gray(" fps")]);
    }
    if job.bytes > 0 {
        let mut written = vec![bold(size(job.bytes))];
        if job.chunks_done > 0 && job.frames_done < job.frames {
            let whole = job.bytes as f64 * job.frames as f64 / job.frames_done.max(1) as f64;
            written.push(gray(format!(" of ≈ {}", size(whole as u64))));
        }
        parts.push(written);
    }
    if let Some(left) = job.left_secs {
        parts.push(vec![bold(duration(left)), gray(" left")]);
    }
    Line(parts.join(&plain("   ")))
}

fn worker_line(
    n: usize,
    worker: &WorkerView,
    numbers: usize,
    digits: usize,
    inner: usize,
    color: bool,
) -> Line {
    let label = gray(format!("worker {n:<numbers$}"));
    if worker.chunk == 0 {
        return Line::of([label, plain("   "), gray("idle")]);
    }
    let done = worker.frames_done as f64 / worker.frames.max(1) as f64;
    let shade = match worker.phase.as_str() {
        "probing" => MAGENTA,
        "measuring" => GREEN,
        "encoding" => ORANGE,
        _ => GRAY,
    };
    let mut detail = clean(&worker.detail);
    if worker.phase == "encoding" {
        if !detail.is_empty() {
            detail.push_str(" · ");
        }
        detail.push_str(&format!(
            "frame {}/{}",
            worker.frames_done.min(worker.frames),
            worker.frames
        ));
    }
    Line::of([
        label,
        plain(format!("   chunk {:>digits$}   ", worker.chunk)),
    ])
    .add(line_gauge(
        inner.saturating_sub(64).clamp(4, 18),
        done,
        color,
    ))
    .add(Line::of([
        plain("   "),
        fg(shade, format!("{:<11}", clean(&worker.phase))),
        gray(detail),
    ]))
}

fn worker_lines(job: &JobView, rows: usize, inner: usize, color: bool) -> Vec<Line> {
    let count = job.workers.len();
    let numbers = count.to_string().len();
    let digits = job.chunks.to_string().len().max(3);
    let line = |i: usize| worker_line(i + 1, &job.workers[i], numbers, digits, inner, color);
    match rows {
        rows if rows >= count => (0..count).map(line).collect(),
        0 => Vec::new(),
        1 => vec![Line::of([gray(format!("{count} workers"))])],
        rows => {
            let shown = rows - 1;
            let mut lines: Vec<Line> = (0..shown).map(line).collect();
            lines.push(Line::of([gray(format!(
                "… {} more workers",
                count - shown
            ))]));
            lines
        }
    }
}

fn job_lines(job: &JobView, inner: usize, rows: usize, color: bool) -> Vec<Line> {
    let mut about: Vec<String> = Vec::new();
    if !job.source.is_empty() {
        about.push(clean(&job.source));
    }
    about.push(size(job.source_bytes));
    let mut about = about.join(" · ");
    if !job.output.is_empty() {
        about.push_str(&format!("  →  {}", clean(&job.output)));
    }
    let encodes = job.steps.iter().any(|s| s == "encode");
    let fixed = if encodes { 5 } else { 3 };
    let head = vec![
        (0, Line::of([bold(clean(&job.name))])),
        (fixed - 1, Line::of([gray(about)])),
    ];
    let mut progress = Vec::new();
    if encodes {
        let done = (job.frames_done as f64 / job.frames.max(1) as f64).clamp(0.0, 1.0);
        let bar = block_bar(inner.saturating_sub(7), done, color).add(Line::of([
            plain("  "),
            bold(format!("{:3} %", (done * 100.0).floor())),
        ]));
        progress = vec![(1, bar), (2, stats(job))];
    }
    let steps = vec![(fixed - 2, stepper(job))];
    let mut warning = Vec::new();
    if !job.warning.is_empty() {
        warning.push((0, Line::of([fg(YELLOW, "▲ "), plain(clean(&job.warning))])));
    }
    let count = job.workers.len();
    let gaps = 1 + usize::from(encodes) + usize::from(count > 0) + warning.len();
    let spaced = fixed + count + warning.len() + gaps + 2 <= rows;
    if fixed + count + warning.len() > rows {
        warning.clear();
    }
    let workers = worker_lines(
        job,
        rows.saturating_sub(fixed + warning.len()),
        inner,
        color,
    );
    let workers = workers.into_iter().map(|line| (0, line)).collect();
    let mut lines = Vec::new();
    for group in [head, progress, steps, workers, warning] {
        let kept = group.into_iter().filter(|(rank, _)| *rank < rows);
        let kept: Vec<Line> = kept.map(|(_, line)| line).collect();
        if spaced && !kept.is_empty() {
            lines.push(Line::default());
        }
        lines.extend(kept);
    }
    if spaced {
        lines.push(Line::default());
    }
    lines
}

fn job_box(s: &Snapshot, width: usize, height: usize, color: bool) -> Vec<Line> {
    if height < 3 {
        return Vec::new();
    }
    let rows = height - 2;
    let title = Line::of([
        fg(MAGENTA, "▶"),
        fg(ORANGE, "▶"),
        plain(" "),
        bold("avet"),
        plain("  "),
        gray(clean(&s.version)),
    ]);
    let mut watching = format!("watching {}", clean(&s.input));
    if s.queued > 0 {
        watching.push_str(&format!(" · {} queued", s.queued));
    }
    let body = match &s.job {
        Some(job) => job_lines(job, width.saturating_sub(4), rows, color),
        None => {
            let mut body = vec![Line::of([gray("waiting for files")])];
            if rows >= 3 {
                body.insert(0, Line::default());
                body.push(Line::default());
            }
            body
        }
    };
    boxed(title, Line::of([gray(watching)]), body, width)
}

fn queue_line(file: &Queued, inner: usize) -> Line {
    spread(
        Line::of([plain(clean(&file.name))]),
        Line::of([gray(format!(
            "{} · {}",
            clean(&file.profile),
            size(file.bytes)
        ))]),
        inner,
    )
}

fn queue_box(s: &Snapshot, width: usize, limit: usize) -> Vec<Line> {
    if limit == 0 || s.queue.is_empty() {
        return Vec::new();
    }
    let inner = width.saturating_sub(4);
    let mut body: Vec<Line> = s
        .queue
        .iter()
        .take(limit)
        .map(|file| queue_line(file, inner))
        .collect();
    let more = s.queued.saturating_sub(body.len());
    if more > 0 {
        body.push(Line::of([gray(format!("… {more} more"))]));
    }
    boxed(Line::of([gray("next")]), Line::default(), body, width)
}

fn done_lines(file: &Finished, inner: usize) -> Vec<Line> {
    let name = plain(clean(&file.name));
    match &file.failed {
        Some(reason) => {
            let (mark, color, word) = if file.retrying {
                ("▲ ", YELLOW, "retrying")
            } else {
                ("✗ ", RED, "failed")
            };
            vec![
                spread(
                    Line::of([fg(color, mark), name]),
                    Line::of([fg(color, word)]),
                    inner,
                ),
                Line::of([plain("  "), gray(clean(reason))]),
            ]
        }
        None => {
            let percent = file.output_bytes as f64 * 100.0 / file.source_bytes.max(1) as f64;
            vec![spread(
                Line::of([fg(GREEN, "✓ "), name]),
                Line::of([
                    gray(format!(
                        "{} → {}  ",
                        size(file.source_bytes),
                        size(file.output_bytes)
                    )),
                    bold(format!("{percent:.0} %")),
                    gray(format!("  {}", duration(file.secs))),
                ]),
                inner,
            )]
        }
    }
}

fn done_box(s: &Snapshot, width: usize, limit: usize) -> Vec<Line> {
    if limit == 0 || s.done.is_empty() {
        return Vec::new();
    }
    let inner = width.saturating_sub(4);
    let body = s.done[s.done.len().saturating_sub(limit)..]
        .iter()
        .flat_map(|file| done_lines(file, inner))
        .collect();
    boxed(Line::of([gray("done")]), Line::default(), body, width)
}

pub fn render(s: &Snapshot, width: usize, height: usize, color: bool) -> Vec<String> {
    let box_width = width.min(MAX_WIDTH).saturating_sub(2);
    let (mut queued, mut done) = (LISTED, LISTED);
    let lines = loop {
        let mut lines = job_box(s, box_width, usize::MAX, color);
        lines.extend(queue_box(s, box_width, queued));
        lines.extend(done_box(s, box_width, done));
        if lines.len() <= height {
            break lines;
        }
        if done > 0 {
            done -= 1;
        } else if queued > 0 {
            queued -= 1;
        } else {
            break job_box(s, box_width, height, color);
        }
    };
    lines
        .iter()
        .map(|line| format!(" {}", line.paint(color)))
        .collect()
}

pub fn hint(color: bool) -> String {
    Line::of([gray("  q quit")]).paint(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(chunk: usize, frames_done: u64, phase: &str, detail: &str) -> WorkerView {
        WorkerView {
            chunk,
            frames_done,
            frames: 1440,
            phase: phase.into(),
            detail: detail.into(),
        }
    }

    fn steps() -> Vec<String> {
        ["prepare", "encode", "audio", "mux", "check"]
            .map(String::from)
            .to_vec()
    }

    fn encoding() -> Snapshot {
        Snapshot {
            version: "1.2.0".into(),
            input: "/input".into(),
            job: Some(JobView {
                name: "Dune Part Two (2024).mkv".into(),
                source: "2160p HEVC HDR10".into(),
                source_bytes: 62_600_000_000,
                output: "AV1 3840×1600 · JOD ≥ 9.7 · CAMBI ≤ 4".into(),
                steps: steps(),
                step: 1,
                chunks_done: 163,
                chunks: 302,
                frames_done: 54_000,
                frames: 100_000,
                fps: 12.42,
                bytes: 2_254_857_830,
                left_secs: Some(3660),
                activity: String::new(),
                workers: vec![
                    worker(164, 250, "probing", "2/7 · crf 39.75"),
                    worker(165, 1440, "measuring", "CVVDP"),
                    worker(166, 720, "encoding", "crf 41"),
                    WorkerView::default(),
                ],
                warning: "chunk 00042 crf 41 capped by max_encoded_percent, not every limit held"
                    .into(),
            }),
            queued: 7,
            queue: vec![
                Queued {
                    name: "Heat (1995).mkv".into(),
                    profile: "movies".into(),
                    bytes: 22_977_000_000,
                },
                Queued {
                    name: "Alien (1979).mkv".into(),
                    profile: "movies-4k".into(),
                    bytes: 65_498_000_000,
                },
            ],
            done: vec![
                Finished {
                    name: "The Batman (2022).mkv".into(),
                    source_bytes: 51_754_000_000,
                    output_bytes: 3_865_000_000,
                    secs: 10_920,
                    ..Finished::default()
                },
                Finished {
                    name: "Broken.mkv".into(),
                    failed: Some(
                        "encoder (chunk 00003) exited with 1: Error: unknown option".into(),
                    ),
                    ..Finished::default()
                },
            ],
        }
    }

    fn idle() -> Snapshot {
        Snapshot {
            job: None,
            queued: 0,
            queue: Vec::new(),
            ..encoding()
        }
    }

    fn copying() -> Snapshot {
        let mut snapshot = encoding();
        let job = snapshot.job.as_mut().unwrap();
        job.steps.retain(|s| s != "encode");
        job.output = "video copied".into();
        job.workers.clear();
        job.chunks = 0;
        snapshot
    }

    fn wide_names() -> Snapshot {
        let mut snapshot = encoding();
        snapshot.job.as_mut().unwrap().name =
            "千と千尋の神隠し (2001) e\u{301}te\u{301}.mkv".into();
        snapshot.queue[0].name = "となりのトトロ".repeat(20);
        snapshot.done[0].name = "もののけ姫".repeat(30);
        snapshot
    }

    fn retrying() -> Snapshot {
        let mut snapshot = encoding();
        snapshot.done[1].retrying = true;
        snapshot
    }

    fn states() -> Vec<Snapshot> {
        vec![
            encoding(),
            retrying(),
            idle(),
            copying(),
            wide_names(),
            Snapshot::default(),
        ]
    }

    fn without_colors(line: &str) -> String {
        let mut text = String::new();
        let mut rest = line;
        while let Some(start) = rest.find("\x1b[") {
            text.push_str(&rest[..start]);
            let end = rest[start..].find('m').expect("an SGR sequence ends in m");
            rest = &rest[start + end + 1..];
        }
        text + rest
    }

    fn plain_frame(snapshot: &Snapshot, width: usize) -> String {
        render(snapshot, width, usize::MAX, false).join("\n")
    }

    #[test]
    fn an_encoding_job_is_drawn_like_the_approved_draft() {
        let expected = "
 ╭─ ▶▶ avet  1.2.0 ────────────────────────────────────────────── watching /input · 7 queued ─╮
 │                                                                                            │
 │ Dune Part Two (2024).mkv                                                                   │
 │ 2160p HEVC HDR10 · 62.6 GB  →  AV1 3840×1600 · JOD ≥ 9.7 · CAMBI ≤ 4                       │
 │                                                                                            │
 │ ████████████████████████████████████████████▊░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░   54 % │
 │ chunk 163/302   12.4 fps   2.3 GB of ≈ 4.2 GB   1h 01m left                                │
 │                                                                                            │
 │ ✓ prepare   ● encode   ○ audio   ○ mux   ○ check                                           │
 │                                                                                            │
 │ worker 1   chunk 164   ━━━───────────────   probing    2/7 · crf 39.75                     │
 │ worker 2   chunk 165   ━━━━━━━━━━━━━━━━━━   measuring  CVVDP                               │
 │ worker 3   chunk 166   ━━━━━━━━━─────────   encoding   crf 41 · frame 720/1440             │
 │ worker 4   idle                                                                            │
 │                                                                                            │
 │ ▲ chunk 00042 crf 41 capped by max_encoded_percent, not every limit held                   │
 │                                                                                            │
 ╰────────────────────────────────────────────────────────────────────────────────────────────╯
 ╭─ next ─────────────────────────────────────────────────────────────────────────────────────╮
 │ Heat (1995).mkv                                                           movies · 23.0 GB │
 │ Alien (1979).mkv                                                       movies-4k · 65.5 GB │
 │ … 5 more                                                                                   │
 ╰────────────────────────────────────────────────────────────────────────────────────────────╯
 ╭─ done ─────────────────────────────────────────────────────────────────────────────────────╮
 │ ✓ The Batman (2022).mkv                                      51.8 GB → 3.9 GB  7 %  3h 02m │
 │ ✗ Broken.mkv                                                                        failed │
 │   encoder (chunk 00003) exited with 1: Error: unknown option                               │
 ╰────────────────────────────────────────────────────────────────────────────────────────────╯";
        assert_eq!(plain_frame(&encoding(), 96), expected[1..]);
    }

    #[test]
    fn the_colored_frame_holds_the_same_text_in_the_logo_colors() {
        let colored = render(&encoding(), 100, usize::MAX, true);
        let plain = render(&encoding(), 100, usize::MAX, false);
        assert_eq!(colored.len(), plain.len());
        assert!(colored[0].contains("\x1b[38;2;220;77;128m▶\x1b[0m\x1b[38;2;243;147;24m▶\x1b[0m"));
        assert!(colored[5].contains("\x1b[38;2;60;60;68m█"));
        for (colored, plain) in colored.iter().zip(&plain) {
            let text = without_colors(colored).replace('█', "░").replace('━', "─");
            assert_eq!(text, plain.replace('█', "░").replace('━', "─"));
            assert!(!plain.contains('\x1b'));
        }
    }

    #[test]
    fn no_line_is_wider_than_the_terminal_at_any_width() {
        for snapshot in states() {
            for columns in 0..=140 {
                for color in [false, true] {
                    for line in render(&snapshot, columns, usize::MAX, color) {
                        let cells = width(&without_colors(&line));
                        assert!(cells <= columns, "{cells} cells at {columns}: {line}");
                    }
                }
            }
        }
    }

    #[test]
    fn every_box_line_ends_at_the_same_column() {
        for snapshot in states() {
            for columns in [20, 47, 80, 100, 140] {
                let lines = render(&snapshot, columns, usize::MAX, false);
                assert!(!lines.is_empty());
                for line in &lines {
                    assert_eq!(width(line), columns.min(MAX_WIDTH) - 1, "{line}");
                }
            }
        }
    }

    #[test]
    fn wide_characters_take_two_cells_and_combining_marks_none() {
        assert_eq!(width("avet"), 4);
        assert_eq!(width("千と千尋"), 8);
        assert_eq!(width("e\u{301}te\u{301}"), 3);
        assert_eq!(width("░█━╸▶→≥…│╭"), 10);
    }

    #[test]
    fn emoji_in_file_names_take_two_cells() {
        assert_eq!(width("⭐✅⚡☕⌚⏳🀄"), 14);
        assert_eq!(width("\u{1F321}"), 1);
    }

    #[test]
    fn a_frame_that_is_too_tall_gives_up_the_lists_first() {
        let snapshot = encoding();
        let all = render(&snapshot, 100, usize::MAX, false).len();
        let job_and_queue = render(&snapshot, 100, all - 1, false).join("\n");
        assert!(job_and_queue.contains("Broken.mkv") && !job_and_queue.contains("The Batman"));
        let job_only = render(&snapshot, 100, 20, false).join("\n");
        assert!(job_only.contains("▲ chunk 00042") && !job_only.contains("─ next "));
        assert_eq!(render(&snapshot, 100, 18, false).len(), 18);
    }

    fn one_worker() -> Snapshot {
        let mut snapshot = encoding();
        snapshot.job.as_mut().unwrap().workers.truncate(1);
        snapshot
    }

    #[test]
    fn every_frame_fits_the_height_and_closes_every_box_it_opens() {
        for snapshot in states().into_iter().chain([one_worker()]) {
            for columns in [60, 100] {
                for height in 0..=40 {
                    let lines = render(&snapshot, columns, height, false);
                    assert!(lines.len() <= height, "{} lines at {height}", lines.len());
                    assert_eq!(lines.is_empty(), height < 3, "at {height}");
                    let mut open = false;
                    for line in &lines {
                        match line.chars().nth(1) {
                            Some('╭') if !open => open = true,
                            Some('╰') if open => open = false,
                            Some('│') if open => {}
                            _ => panic!("at {height} rows and {columns} columns: {line}"),
                        }
                    }
                    assert!(
                        !open,
                        "a box stays open at {height} rows and {columns} columns"
                    );
                }
            }
        }
    }

    fn job_box_texts(snapshot: &Snapshot, height: usize) -> Vec<String> {
        let lines = render(snapshot, 100, height, false);
        let inside = lines.iter().skip(1).take(lines.len().saturating_sub(2));
        inside
            .map(|line| line.trim_matches([' ', '│']).to_owned())
            .collect()
    }

    #[test]
    fn a_job_box_that_does_not_fit_loses_its_empty_lines_then_the_warning_then_the_workers() {
        let snapshot = encoding();
        let has = |height: usize, text: &str| {
            let texts = job_box_texts(&snapshot, height);
            texts.iter().any(|line| line.contains(text))
        };
        assert!(job_box_texts(&snapshot, 18).contains(&String::new()));
        for height in [17, 12] {
            let texts = job_box_texts(&snapshot, height);
            assert_eq!(texts.len(), 10, "at {height}");
            assert!(!texts.contains(&String::new()));
            assert!(has(height, "▲ chunk 00042") && has(height, "worker 4   idle"));
        }
        assert!(!has(11, "▲") && has(11, "worker 4   idle"));
        assert!(has(10, "worker 2 ") && !has(10, "worker 3 ") && has(10, "… 2 more workers"));
        assert!(has(9, "worker 1 ") && !has(9, "worker 2 ") && has(9, "… 3 more workers"));
        assert!(!has(8, "worker 1 ") && has(8, "4 workers"));
        assert!(!has(7, "workers") && has(7, "● encode") && has(7, "2160p HEVC"));
        assert!(!has(6, "2160p HEVC") && has(6, "● encode"));
        assert!(!has(5, "● encode") && has(5, "chunk 163/302"));
        assert!(!has(4, "chunk 163/302") && has(4, "54 %"));
        assert_eq!(job_box_texts(&snapshot, 3), ["Dune Part Two (2024).mkv"]);
    }

    #[test]
    fn a_small_window_keeps_the_one_worker_and_the_warning_without_empty_lines() {
        let snapshot = one_worker();
        assert_eq!(job_box_texts(&snapshot, 15).len(), 13);
        for height in [14, 9] {
            let texts = job_box_texts(&snapshot, height);
            assert_eq!(texts.len(), 7, "at {height}");
            assert!(texts[5].starts_with("worker 1 ") && texts[6].starts_with("▲ chunk 00042"));
        }
        let idle = render(&idle(), 100, 3, false);
        assert!(idle[1].contains("waiting for files") && idle[2].starts_with(" ╰"));
    }

    #[test]
    fn an_idle_avet_says_it_waits_for_files() {
        let frame = plain_frame(&idle(), 100);
        assert!(frame.contains("│ waiting for files "));
        let lines: Vec<&str> = frame.lines().collect();
        assert!(
            lines[1].trim_matches(['│', ' ']).is_empty()
                && lines[3].trim_matches(['│', ' ']).is_empty()
        );
        assert!(lines[4].starts_with(" ╰"));
        assert!(frame.contains(" watching /input ─╮"));
        assert!(!frame.contains("─ next "));
        assert!(frame.contains("─ done "));
    }

    #[test]
    fn a_copy_job_shows_no_progress_bar_and_no_encode_step() {
        let frame = plain_frame(&copying(), 100);
        assert!(frame.contains("2160p HEVC HDR10 · 62.6 GB  →  video copied"));
        assert!(frame.contains("✓ prepare   ● audio   ○ mux   ○ check"));
        assert!(
            !frame.contains('█') && !frame.contains("chunk 163") && !frame.contains("○ encode")
        );
    }

    #[test]
    fn a_job_shows_only_what_is_known_so_far() {
        let mut snapshot = encoding();
        let job = snapshot.job.as_mut().unwrap();
        *job = JobView {
            name: job.name.clone(),
            source_bytes: job.source_bytes,
            steps: steps(),
            ..JobView::default()
        };
        let frame = plain_frame(&snapshot, 100);
        assert!(frame.contains("│ 62.6 GB  "));
        assert!(frame.contains("   0 % │"));
        assert!(frame.contains("● prepare   ○ encode"));
        assert!(!frame.contains("worker") && !frame.contains('▲') && !frame.contains("fps"));
    }

    #[test]
    fn a_job_that_prepares_names_its_step_where_the_numbers_of_the_encode_come_later() {
        let mut snapshot = encoding();
        let encoding = plain_frame(&snapshot, 100);
        let job = snapshot.job.as_mut().unwrap();
        *job = JobView {
            name: job.name.clone(),
            source_bytes: job.source_bytes,
            steps: steps(),
            activity: "detecting scenes".into(),
            ..JobView::default()
        };
        let preparing = plain_frame(&snapshot, 100);
        let row = |frame: &str, text: &str| frame.lines().position(|line| line.contains(text));
        assert_eq!(row(&preparing, "│ detecting scenes "), Some(6));
        assert_eq!(row(&encoding, "│ chunk 163/302 "), Some(6));
        assert_eq!(row(&preparing, "   0 % │"), row(&encoding, "  54 % │"));
        assert_eq!(row(&preparing, "● prepare"), row(&encoding, "● encode"));
    }

    #[test]
    fn the_size_still_to_come_is_only_projected_from_finished_chunks() {
        let mut snapshot = encoding();
        let job = snapshot.job.as_mut().unwrap();
        job.chunks_done = 0;
        job.left_secs = None;
        assert!(plain_frame(&snapshot, 100).contains("chunk 0/302   12.4 fps   2.3 GB   "));
    }

    #[test]
    fn control_characters_in_a_file_name_do_not_reach_the_terminal() {
        let mut snapshot = encoding();
        snapshot.job.as_mut().unwrap().name = "a\x1b[2Jb\nc.mkv".into();
        snapshot.queue[0].name = "tab\there.mkv".into();
        let frame = render(&snapshot, 100, usize::MAX, false).join("");
        assert!(frame.contains("a?[2Jb?c.mkv") && frame.contains("tab?here.mkv"));
        assert!(!frame.contains(['\x1b', '\n', '\t']));
    }

    #[test]
    fn a_failure_avet_retries_is_shown_as_retrying_not_as_failed() {
        let frame = plain_frame(&retrying(), 96);
        let line = frame
            .lines()
            .find(|line| line.contains("Broken.mkv"))
            .unwrap();
        assert!(line.starts_with(" │ ▲ Broken.mkv "), "{line}");
        assert!(line.ends_with(" retrying │"), "{line}");
        assert!(frame.contains(" │   encoder (chunk 00003) exited with 1: Error: unknown option "));
        assert!(!frame.contains('✗') && !frame.contains("failed"));
        let colored = render(&retrying(), 96, usize::MAX, true).join("\n");
        assert!(colored.contains("\x1b[38;2;245;194;17m▲ \x1b[0m"));
        assert!(colored.contains("\x1b[38;2;245;194;17mretrying\x1b[0m"));
    }

    #[test]
    fn bars_fill_by_eighths_and_half_cells() {
        let text = |line: Line| line.paint(false);
        assert_eq!(text(block_bar(4, 0.0, false)), "░░░░");
        assert_eq!(text(block_bar(4, 0.5, false)), "██░░");
        assert_eq!(text(block_bar(4, 0.6, false)), "██▍░");
        assert_eq!(text(block_bar(4, 1.0, false)), "████");
        assert_eq!(text(block_bar(4, 7.0, false)), "████");
        assert_eq!(text(line_gauge(4, 0.3, false)), "━───");
        assert_eq!(text(line_gauge(4, 0.4, false)), "━╸──");
        assert_eq!(text(line_gauge(4, 1.0, false)), "━━━━");
        assert_eq!(text(block_bar(0, 0.5, false)), "");
    }

    #[test]
    fn sizes_and_durations_read_like_the_draft() {
        assert_eq!(size(0), "0.0 MB");
        assert_eq!(size(500_000_000), "500.0 MB");
        assert_eq!(size(62_600_000_000), "62.6 GB");
        assert_eq!(duration(42), "42s");
        assert_eq!(duration(185), "3m 05s");
        assert_eq!(duration(3660), "1h 01m");
    }

    #[test]
    fn worker_rows_keep_their_columns_past_nine_workers() {
        let mut snapshot = encoding();
        let job = snapshot.job.as_mut().unwrap();
        job.workers = (0..12)
            .map(|i| worker(164 + i, 720, "encoding", "crf 41"))
            .collect();
        let frame = plain_frame(&snapshot, 100);
        let columns: Vec<usize> = frame
            .lines()
            .filter(|line| line.contains("worker "))
            .map(|line| width(&line[..line.find("chunk").unwrap()]))
            .collect();
        assert_eq!(columns.len(), 12);
        assert!(columns.iter().all(|&c| c == columns[0]), "{frame}");
    }
}
