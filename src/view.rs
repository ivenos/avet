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
mod tests;
