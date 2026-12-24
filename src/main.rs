mod audio;
mod av1;
mod config;
mod container;
mod crop;
mod encode;
mod ext;
mod ffms2;
mod grain;
mod hdr;
mod hevc;
mod interlace;
mod job;
mod mkv;
mod notify;
mod provenance;
mod resume;
mod retitle;
mod scanner;
mod scene;
#[cfg(test)]
mod schema;
mod source;
mod status;
mod subtitle;
mod target_quality;
mod terminal;
mod title;
mod view;
mod workers;

use anyhow::{Context, Result};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::field::{Field, Visit};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::field::{RecordFields, VisitOutput};
use tracing_subscriber::fmt::FormatFields;
use tracing_subscriber::fmt::format::{DefaultVisitor, Writer};
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

const VERSION: &str = match option_env!("AVET_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => "dev",
};

const ORPHAN_SWEEP: Duration = Duration::from_secs(3600);

const USAGE: &str = "usage: avet [--input FOLDER] [--output FOLDER]
       avet status [--output FOLDER]
       avet retitle [--profile PROFILE] [--apply] PATH...
       avet --version | --help
avet watches the input folder and writes to the output folder. Without the options these are INPUT_DIR and OUTPUT_DIR, or ./input and ./output.
avet status shows what the avet running on the output folder is doing, until q or Ctrl+C.
avet retitle names the audio and subtitle tracks of the .mkv files in PATH by the title templates of PROFILE, a profile folder or its encode.toml, or by the default ones. It prints each new title and writes it with --apply.";

#[derive(Debug, Default, PartialEq)]
struct Folders {
    input: Option<PathBuf>,
    output: Option<PathBuf>,
}

enum Invocation {
    Watch(Folders),
    Status(Folders),
    Reply(String),
    Retitle(retitle::Options),
}

fn main() -> Result<()> {
    let mut args = std::env::args_os();
    let program = args.next().unwrap_or_default();
    let folders = match invocation(&with_program_name(&program, args.collect()))? {
        Invocation::Watch(folders) => folders,
        Invocation::Status(folders) => return status::show(&folders.output()),
        Invocation::Reply(reply) => {
            println!("{reply}");
            return Ok(());
        }
        Invocation::Retitle(options) => {
            if !retitle::run(&options)? {
                std::process::exit(1);
            }
            return Ok(());
        }
    };
    init_logging();
    ffms2::silence_ffmpeg();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !hdr::EXPECTED_PANIC.get() {
            default_hook(info);
        }
    }));

    let input_dir = folders.input();
    let output_dir = folders.output();
    let poll_interval = env_u64("POLL_INTERVAL", 60).clamp(1, u32::MAX.into());
    notify::init(std::env::var("NOTIFY_URL").ok().as_deref());

    tracing::info!(
        version = %VERSION,
        input = %input_dir.display(),
        output = %output_dir.display(),
        poll_s = poll_interval,
        "avet started"
    );

    ensure_dirs(&input_dir, &output_dir)?;

    let ctx = job::JobContext {
        input_dir: input_dir.clone(),
        output_dir: output_dir.clone(),
        poll: Duration::from_secs(poll_interval),
    };

    let shutdown = shutdown_signal();
    let Some(_output_lock) = lock_folder(&output_dir, &shutdown).with_context(|| {
        format!(
            "the output folder {} has to be writable",
            output_dir.display()
        )
    })?
    else {
        return Ok(());
    };
    let Some(_input_lock) = lock_folder(&input_dir, &shutdown).with_context(|| {
        format!(
            "the input folder {} has to be writable",
            input_dir.display()
        )
    })?
    else {
        return Ok(());
    };
    let _status = status::start(&input_dir, &output_dir, ctx.poll, shows_view());

    let mut swept: Option<std::time::Instant> = None;
    loop {
        if swept.is_none_or(|at| at.elapsed() >= ORPHAN_SWEEP) {
            resume::remove_orphans(&input_dir, &output_dir);
            swept = Some(std::time::Instant::now());
        }
        let scanned = scanner::scan(&input_dir, &output_dir).map(|jobs| {
            jobs.into_iter()
                .filter(|j| job::RETRIES.due(j))
                .collect::<Vec<_>>()
        });
        match scanned {
            Err(e) => tracing::error!("scanner error: {e:#}"),
            Ok(jobs) if jobs.is_empty() => {
                status::queued(&jobs);
                tracing::debug!("no jobs - sleeping {poll_interval}s");
            }
            Ok(jobs) => {
                tracing::debug!("{} job(s) queued", jobs.len());
                status::queued(&jobs);
                for j in &jobs {
                    if shutdown.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    let stem = j.stem();
                    if j.delivered {
                        status::dequeue(j);
                        if let Err(e) = job::finish_delivery(j, &ctx) {
                            scanner::report(format!(
                                "[{stem}] output is in place, but archiving the source failed: {e:#}"
                            ));
                        }
                        continue;
                    }
                    let profile = resume::profile_id(&j.encode_toml);

                    status::begin(j);
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        job::run(j, &ctx)
                    }))
                    .unwrap_or_else(|panic| {
                        Err(anyhow::anyhow!("avet panicked: {}", panic_message(&*panic)))
                    });
                    match result {
                        Ok(()) => job::RETRIES.clear(j),
                        Err(e) => job::handle_failure(
                            j,
                            &ctx,
                            stem,
                            &e,
                            shutdown.load(Ordering::Relaxed),
                            profile.as_deref(),
                        ),
                    }
                    status::end();
                    if shutdown.load(Ordering::Relaxed) {
                        tracing::info!("stopping after {stem}");
                        return Ok(());
                    }
                }
            }
        }

        for _ in 0..poll_interval {
            std::thread::sleep(Duration::from_secs(1));
            if shutdown.load(Ordering::Relaxed) {
                return Ok(());
            }
        }
    }
}

/// The image links `status` to avet, for `docker compose exec avet status`.
fn with_program_name(
    program: &std::ffi::OsStr,
    mut args: Vec<std::ffi::OsString>,
) -> Vec<std::ffi::OsString> {
    if std::path::Path::new(program).file_name() == Some("status".as_ref()) {
        args.insert(0, "status".into());
    }
    args
}

fn shows_view() -> bool {
    env_u64("STATUS_VIEW", 1) != 0 && color_terminal()
}

fn color_terminal() -> bool {
    use std::io::IsTerminal;
    std::env::var("TERM").is_ok_and(|term| term != "dumb") && std::io::stdout().is_terminal()
}

/// Work folders record the path of their source, which has to stay the same however the folder is given.
fn absolute(folder: PathBuf) -> PathBuf {
    std::path::absolute(&folder).unwrap_or(folder)
}

impl Folders {
    fn parse(args: &[std::ffi::OsString], known: &[&str]) -> Result<Self> {
        let mut folders = Folders::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let option = known
                .iter()
                .find(|option| arg == **option)
                .with_context(|| format!("unknown argument {}", arg.to_string_lossy()))?;
            let folder = args
                .next()
                .filter(|folder| !folder.is_empty())
                .with_context(|| format!("{option} needs a folder"))?;
            match *option {
                "--input" => folders.input = Some(folder.into()),
                _ => folders.output = Some(folder.into()),
            }
        }
        Ok(folders)
    }

    fn input(&self) -> PathBuf {
        absolute(
            self.input
                .clone()
                .unwrap_or_else(|| env_path("INPUT_DIR", "./input")),
        )
    }

    fn output(&self) -> PathBuf {
        absolute(
            self.output
                .clone()
                .unwrap_or_else(|| env_path("OUTPUT_DIR", "./output")),
        )
    }
}

fn invocation(args: &[std::ffi::OsString]) -> Result<Invocation> {
    let usage = |e: anyhow::Error| anyhow::anyhow!("{e}\n{USAGE}");
    match args {
        [a, rest @ ..] if a == "status" => Folders::parse(rest, &["--output"])
            .map(Invocation::Status)
            .map_err(usage),
        [a] if a == "--version" || a == "-V" => Ok(Invocation::Reply(format!("avet {VERSION}"))),
        [a] if a == "--help" || a == "-h" => Ok(Invocation::Reply(USAGE.into())),
        [a, rest @ ..] if a == "retitle" => retitle::Options::parse(rest)
            .map(Invocation::Retitle)
            .map_err(usage),
        _ => Folders::parse(args, &["--input", "--output"])
            .map(Invocation::Watch)
            .map_err(usage),
    }
}

/// Ends the scan loop between jobs. Killed instead, the orphaned encoders keep writing
/// chunk files the restarted instance starts writing too.
fn shutdown_signal() -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));

    let watched: &[i32] = if hangup_ignored() {
        &[SIGTERM, SIGINT]
    } else {
        &[SIGTERM, SIGINT, SIGHUP]
    };
    let mut signals = match Signals::new(watched) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(
                "could not install signal handlers ({e}) - avet will keep running on SIGTERM until it is killed"
            );
            return flag;
        }
    };
    let set = Arc::clone(&flag);
    std::thread::spawn(move || {
        // Kept iterating for the process lifetime: dropping `Signals` leaves its own
        // no-op handler installed, and every later signal short of SIGKILL is swallowed.
        for _ in signals.forever() {
            if set.swap(true, Ordering::Relaxed) {
                tracing::warn!("second signal - stopping now, the current file stays unfinished");
                status::stop();
                ext::exit_with_tools(130);
            }
            job::ATTEMPTS.stop_requested();
            tracing::info!("signal received - finishing the current job, then stopping");
        }
    });

    flag
}

/// A second instance on the same input or output would encode the same files, so it waits.
fn lock_folder(dir: &std::path::Path, shutdown: &AtomicBool) -> Result<Option<std::fs::File>> {
    let path = dir.join(".avet.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    let mut announced = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) if !announced => {
                tracing::warn!(
                    "another avet works on {} - waiting until it stops",
                    dir.display()
                );
                announced = true;
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => {
                tracing::warn!(
                    "cannot lock {} ({e}) - a second avet on this folder would go unnoticed",
                    path.display()
                );
                return Ok(Some(file));
            }
        }
        for _ in 0..5 {
            std::thread::sleep(Duration::from_secs(1));
            if shutdown.load(Ordering::Relaxed) {
                return Ok(None);
            }
        }
    }
}

pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message")
}

fn init_logging() {
    let filter = log_filter(std::env::var("RUST_LOG").ok());

    let name_length = std::env::var("LOG_NAME_LENGTH").ok();
    let max = name_length
        .as_deref()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0);
    let log = tracing_subscriber::fmt::layer()
        .with_target(false)
        .with_ansi(color_terminal())
        .fmt_fields(ShortNames(max))
        .with_writer(terminal::LogWriter);
    tracing_subscriber::registry()
        .with(log.with_filter(filter))
        .with(status::Warnings.with_filter(tracing_subscriber::filter::LevelFilter::WARN))
        .init();
    if let Some(v) = name_length.filter(|_| max.is_none()) {
        tracing::warn!("LOG_NAME_LENGTH has invalid value {v:?} - logging full names");
    }
}

fn log_filter(rust_log: Option<String>) -> EnvFilter {
    rust_log
        .filter(|v| v.split(',').any(|d| !d.trim().is_empty()))
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new("info"))
}

struct ShortNames(Option<usize>);

impl<'w> FormatFields<'w> for ShortNames {
    fn format_fields<R: RecordFields>(&self, writer: Writer<'w>, fields: R) -> std::fmt::Result {
        let mut visitor = ShortNameVisitor {
            inner: DefaultVisitor::new(writer, true),
            max: self.0,
        };
        fields.record(&mut visitor);
        visitor.inner.finish()
    }
}

struct ShortNameVisitor<'w> {
    inner: DefaultVisitor<'w>,
    max: Option<usize>,
}

impl Visit for ShortNameVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.inner.record_str(field, value)
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.inner.record_error(field, value)
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() != "message" {
            return self.inner.record_debug(field, value);
        }
        let message = one_line_name(&format!("{value:?}"));
        match self.max.and_then(|max| short_name(&message, max)) {
            Some(short) => self.inner.record_debug(field, &format_args!("{short}")),
            None => self.inner.record_debug(field, &format_args!("{message}")),
        }
    }
}

fn one_line_name(message: &str) -> String {
    let named = match name_in_brackets(message) {
        Some(name) if name.contains(['\n', '\r']) => {
            message.replace(name, &name.replace('\n', "\\n").replace('\r', "\\r"))
        }
        _ => message.to_string(),
    };
    let mut text = String::with_capacity(named.len());
    let mut rest = named.as_str();
    while let Some(i) = rest.find(['\n', '\r']) {
        let (line, tail) = (&rest[..i], &rest[i + 1..]);
        text.push_str(line);
        match (rest.as_bytes()[i], starts_like_a_record(tail)) {
            (b'\n', true) => text.push_str("\\n"),
            (b'\r', true) => text.push_str("\\r"),
            (byte, _) => text.push(byte as char),
        }
        rest = tail;
    }
    text + rest
}

fn name_in_brackets(message: &str) -> Option<&str> {
    let rest = message.strip_prefix('[')?;
    let end = rest
        .match_indices(']')
        .map(|(i, _)| i)
        .find(|&i| rest[i + 1..].is_empty() || rest[i + 1..].starts_with(' '))?;
    Some(&rest[..end])
}

fn starts_like_a_record(line: &str) -> bool {
    let b = line
        .trim_start_matches(|c: char| !c.is_ascii_graphic())
        .as_bytes();
    b.len() > 10
        && (b[4], b[7], b[10]) == (b'-', b'-', b'T')
        && [0, 1, 2, 3, 5, 6, 8, 9]
            .iter()
            .all(|&i| b[i].is_ascii_digit())
}

fn short_name(message: &str, max: usize) -> Option<String> {
    let rest = message.strip_prefix('[')?;
    let first_line = rest.split('\n').next().unwrap_or(rest);
    let mut depth = 1;
    let (end, _) = first_line.char_indices().find(|&(_, c)| {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
        depth == 0
    })?;
    let name = &rest[..end];
    (name.chars().count() > max).then(|| {
        format!(
            "[{}…]{}",
            name.chars().take(max).collect::<String>(),
            &rest[end + 1..]
        )
    })
}

fn env_path(var: &str, default: &str) -> PathBuf {
    path_or_default(var, std::env::var_os(var), default)
}

fn path_or_default(var: &str, value: Option<std::ffi::OsString>, default: &str) -> PathBuf {
    match value {
        None => default.into(),
        Some(v) if v.is_empty() => {
            tracing::warn!("{var} has invalid value \"\" - using default {default}");
            default.into()
        }
        Some(v) => v.into(),
    }
}

fn env_u64(var: &str, default: u64) -> u64 {
    match std::env::var(var) {
        Err(_) => default,
        Ok(v) => match v.parse() {
            Ok(n) => n,
            Err(_) => {
                tracing::warn!("{var} has invalid value {v:?} - using default {default}");
                default
            }
        },
    }
}

fn ensure_dirs(input_dir: &std::path::Path, output_dir: &std::path::Path) -> Result<()> {
    let create = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir).with_context(|| format!("create directory: {}", dir.display()))
    };
    let inside = || {
        anyhow::anyhow!(
            "the output folder {} is inside the input folder {}",
            output_dir.display(),
            input_dir.display()
        )
    };
    create(input_dir)?;
    if resolved(output_dir)?.starts_with(resolved(input_dir)?) {
        return Err(inside());
    }
    create(output_dir)?;
    let output =
        std::fs::metadata(output_dir).with_context(|| format!("read {}", output_dir.display()))?;
    if holds_dir(input_dir, &output) {
        return Err(inside());
    }
    Ok(())
}

/// Two bind mounts of one folder differ in path, not in device and inode.
fn holds_dir(dir: &std::path::Path, target: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(dir).is_ok_and(|m| (m.dev(), m.ino()) == (target.dev(), target.ino()))
        || std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.file_type().is_ok_and(|t| t.is_dir()) && holds_dir(&e.path(), target))
}

fn resolved(path: &std::path::Path) -> Result<PathBuf> {
    let existing = path
        .ancestors()
        .find(|a| a.as_os_str().is_empty() || a.exists())
        .unwrap_or(path);
    let start = if existing.as_os_str().is_empty() {
        std::path::Path::new(".")
    } else {
        existing
    };
    let mut real = start
        .canonicalize()
        .with_context(|| format!("resolve {}", start.display()))?;
    for part in path.strip_prefix(existing).unwrap_or(path).components() {
        match part {
            std::path::Component::ParentDir => {
                real.pop();
            }
            std::path::Component::Normal(name) => real.push(name),
            _ => {}
        }
    }
    Ok(real)
}

/// `nohup` starts a program with SIGHUP ignored, as the SigIgn mask in /proc shows.
fn hangup_ignored() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|l| l.strip_prefix("SigIgn:").map(|m| m.trim().to_owned()))
        })
        .and_then(|mask| u64::from_str_radix(&mask, 16).ok())
        .is_some_and(|mask| mask & (1 << (SIGHUP - 1)) != 0)
}

#[cfg(test)]
mod tests;
