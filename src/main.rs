mod audio;
mod av1;
mod config;
mod container;
mod crop;
mod done_command;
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

const USAGE: &str = "usage: avet [--once] [--input FOLDER] [--output FOLDER]
       avet status [--output FOLDER]
       avet retitle [--profile PROFILE] [--apply] PATH...
       avet --version | --help
avet watches the input folder and writes to the output folder. Without the options these are INPUT_DIR and OUTPUT_DIR, or ./input and ./output. With --once it ends when there is nothing left to encode, with exit code 1 if the input folder still holds videos.
avet status shows what the avet running on the output folder is doing, until q or Ctrl+C.
avet retitle names the audio and subtitle tracks of the .mkv files in PATH by the title templates of PROFILE, a profile folder or its encode.toml, or by the default ones. It prints each new title and writes it with --apply.";

#[derive(Debug, Default, PartialEq)]
struct Folders {
    input: Option<PathBuf>,
    output: Option<PathBuf>,
}

enum Invocation {
    Watch(Folders),
    Once(Folders),
    Status(Folders),
    Reply(String),
    Retitle(retitle::Options),
}

fn main() -> Result<()> {
    let mut args = std::env::args_os();
    let program = args.next().unwrap_or_default();
    let (folders, once) = match invocation(&with_program_name(&program, args.collect()))? {
        Invocation::Watch(folders) => (folders, false),
        Invocation::Once(folders) => (folders, true),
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
    work(&folders, once)?;
    ext::end_tools();
    if once {
        if INTERRUPTED.load(Ordering::Relaxed) {
            ext::exit_interrupted();
        }
        if scanner::video_left(&folders.input()) {
            std::process::exit(1);
        }
    }
    Ok(())
}

fn work(folders: &Folders, once: bool) -> Result<()> {
    let input_dir = folders.input();
    let output_dir = folders.output();
    let poll_interval = env_u64("POLL_INTERVAL", 60).clamp(1, u32::MAX.into());
    notify::init(std::env::var("NOTIFY_URL").ok().as_deref());
    done_command::init(std::env::var_os("DONE_COMMAND"));

    tracing::info!(
        version = %VERSION,
        input = %input_dir.display(),
        output = %output_dir.display(),
        poll_s = poll_interval,
        "avet started"
    );

    if once && !input_dir.is_dir() {
        anyhow::bail!("there is no input folder {}", input_dir.display());
    }
    ensure_dirs(&input_dir, &output_dir)?;

    let ctx = job::JobContext {
        input_dir: input_dir.clone(),
        output_dir: output_dir.clone(),
        poll: Duration::from_secs(poll_interval),
    };

    let shutdown = shutdown_signal(once);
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

    watch(&ctx, &shutdown, once);
    let left = scanner::scan_quietly(&input_dir, &output_dir).unwrap_or_default();
    notify::queue_ended(&left.jobs);
    Ok(())
}

/// Scans anew after every video. Ends on a signal, and with `once` when nothing is left to encode.
fn watch(ctx: &job::JobContext, shutdown: &AtomicBool, once: bool) {
    const SCAN_ERRORS: u32 = 3;

    let mut swept: Option<std::time::Instant> = None;
    let mut being_copied = std::collections::HashSet::new();
    let mut scan_errors = 0;
    loop {
        if shutdown.load(Ordering::Relaxed) {
            return;
        }
        if swept.is_none_or(|at| at.elapsed() >= ORPHAN_SWEEP) {
            resume::remove_orphans(&ctx.input_dir, &ctx.output_dir);
            swept = Some(std::time::Instant::now());
        }
        match scanner::scan(&ctx.input_dir, &ctx.output_dir) {
            Err(e) => {
                tracing::error!("scanner error: {e:#}");
                status::unreadable(&ctx.input_dir, &e);
                scan_errors += 1;
                if once && scan_errors >= SCAN_ERRORS {
                    return;
                }
            }
            Ok(scan) => {
                scan_errors = 0;
                job::check_profiles(&scan.jobs, ctx);
                status::attention(&scan, &ctx.input_dir);
                let jobs = scan.jobs;
                if jobs.iter().all(|j| job::RETRIES.given_up(j)) {
                    if once {
                        if !jobs.is_empty() {
                            tracing::warn!(
                                "ending with {} video(s) left that failed for now",
                                jobs.len()
                            );
                        }
                        return;
                    }
                    notify::queue_ended(&jobs);
                }
                let mut due = job::RETRIES.in_turn(jobs);
                due.retain(|j| !(once && job::RETRIES.given_up(j)));
                status::queued(&due);
                let mut open = due
                    .iter()
                    .filter(|j| !being_copied.contains(&j.source_file));
                if let Some(next) = open.next() {
                    tracing::debug!("{} job(s) queued", due.len());
                    if work_on(next, ctx, open.next().is_some(), shutdown) {
                        being_copied.clear();
                    } else {
                        being_copied.insert(next.source_file.clone());
                    }
                    continue;
                }
                if due.is_empty() {
                    tracing::debug!("no jobs - sleeping {}s", ctx.poll.as_secs());
                }
            }
        }

        being_copied.clear();
        for _ in 0..ctx.poll.as_secs() {
            std::thread::sleep(Duration::from_secs(1));
            if shutdown.load(Ordering::Relaxed) {
                return;
            }
        }
    }
}

/// False for a video that is still being copied.
fn work_on(
    j: &scanner::Job,
    ctx: &job::JobContext,
    others_wait: bool,
    shutdown: &AtomicBool,
) -> bool {
    let stem = j.stem();
    if j.delivered {
        status::begin(j);
        if let Err(e) = job::finish_delivery(j, ctx) {
            scanner::report(format!(
                "[{stem}] output is in place, but archiving the source failed: {e:#}"
            ));
        }
        status::end();
        return true;
    }
    let profile = resume::profile_id(&j.encode_toml);

    status::begin(j);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        job::run(j, ctx, others_wait)
    }))
    .unwrap_or_else(|panic| Err(anyhow::anyhow!("avet panicked: {}", panic_message(&*panic))));
    let worked = !matches!(result, Ok(job::Outcome::NotStarted));
    match result {
        Ok(_) => job::RETRIES.clear(j),
        Err(e) => job::handle_failure(
            j,
            ctx,
            stem,
            &e,
            shutdown.load(Ordering::Relaxed),
            profile.as_deref(),
        ),
    }
    status::end();
    if shutdown.load(Ordering::Relaxed) {
        tracing::info!("stopping after {stem}");
    }
    worked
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
        _ => {
            let once = args.iter().any(|a| a == "--once");
            let folders: Vec<_> = args.iter().filter(|a| *a != "--once").cloned().collect();
            Folders::parse(&folders, &["--input", "--output"])
                .map(if once {
                    Invocation::Once
                } else {
                    Invocation::Watch
                })
                .map_err(usage)
        }
    }
}

/// Ends the scan loop between jobs. Killed instead, the orphaned encoders keep writing
/// chunk files the restarted instance starts writing too.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn shutdown_signal(once: bool) -> Arc<AtomicBool> {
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
        for signal in signals.forever() {
            if signal == SIGINT {
                INTERRUPTED.store(true, Ordering::Relaxed);
            }
            if set.swap(true, Ordering::Relaxed) {
                tracing::warn!("second signal - stopping now, the current file stays unfinished");
                status::stop();
                ext::exit_with_tools(once && signal == SIGINT);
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
mod tests {
    use super::*;

    #[test]
    fn an_output_folder_inside_the_input_folder_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let input = dir.path().join("input");
        assert!(ensure_dirs(&input, &dir.path().join("output")).is_ok());
        assert!(ensure_dirs(&input, &input.join("movies/out")).is_err());
        assert!(ensure_dirs(&input, &input).is_err());
        assert!(ensure_dirs(&input, &dir.path().join("input-out")).is_ok());
    }

    #[test]
    fn a_refused_output_folder_is_not_created_and_links_and_dots_are_followed() {
        let dir = tempfile::TempDir::new().unwrap();
        let input = dir.path().join("input");
        assert!(ensure_dirs(&input, &input.join("movies/out")).is_err());
        assert!(!input.join("movies").exists());

        std::os::unix::fs::symlink(&input, dir.path().join("link")).unwrap();
        assert!(ensure_dirs(&input, &dir.path().join("link/out")).is_err());
        assert!(ensure_dirs(&input, &input.join("new/../../out")).is_ok());
        assert!(dir.path().join("out").is_dir());
    }

    #[test]
    fn the_output_folder_is_found_under_the_input_by_device_and_inode_without_following_links() {
        let dir = tempfile::TempDir::new().unwrap();
        let input = dir.path().join("input");
        let out = input.join("p/out");
        std::fs::create_dir_all(&out).unwrap();
        std::os::unix::fs::symlink(&out, dir.path().join("mount")).unwrap();
        let mounted = std::fs::metadata(dir.path().join("mount")).unwrap();
        assert!(holds_dir(&input, &mounted));
        assert!(holds_dir(&input, &std::fs::metadata(&input).unwrap()));

        let other = dir.path().join("output");
        std::fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(&other, input.join("p/link")).unwrap();
        assert!(!holds_dir(&input, &std::fs::metadata(&other).unwrap()));
        assert!(ensure_dirs(&input, &other).is_ok());
    }

    #[test]
    fn an_empty_input_or_output_dir_falls_back_to_the_default() {
        assert_eq!(
            path_or_default("OUTPUT_DIR", Some("".into()), "./output"),
            PathBuf::from("./output")
        );
        assert_eq!(
            path_or_default("OUTPUT_DIR", None, "./output"),
            PathBuf::from("./output")
        );
        assert_eq!(
            path_or_default("INPUT_DIR", Some("/media/in".into()), "./input"),
            PathBuf::from("/media/in")
        );
    }

    #[test]
    fn an_empty_or_blank_rust_log_logs_at_info() {
        for blank in ["", " ", ",", " , "] {
            assert_eq!(
                log_filter(Some(blank.into())).to_string(),
                "info",
                "{blank:?}"
            );
        }
        assert_eq!(log_filter(None).to_string(), "info");
        assert_eq!(log_filter(Some("debug".into())).to_string(), "debug");
        assert_eq!(
            log_filter(Some("avet=trace".into())).to_string(),
            "avet=trace"
        );
    }

    #[test]
    fn log_name_length_cuts_only_the_name_in_front_of_a_job_line() {
        assert_eq!(
            short_name(
                "[Dune.Part.Two.2024.2160p.UHD.BluRay] encoding: 4 chunks",
                10
            )
            .as_deref(),
            Some("[Dune.Part.…] encoding: 4 chunks")
        );
        assert_eq!(
            short_name("[Amélie.2001.1080p] done", 6).as_deref(),
            Some("[Amélie…] done")
        );
        assert_eq!(
            short_name("[[SubsPlease] Show - 01 [A1B2]] done", 12).as_deref(),
            Some("[[SubsPlease]…] done")
        );
        assert_eq!(short_name("[Short] done", 10), None);
        assert_eq!(short_name("avet started", 3), None);
        assert_eq!(short_name("[never closed", 3), None);
        assert_eq!(
            short_name("[Show [1080p] job failed\nparse encode.toml\n  |  ]", 4),
            None
        );
    }

    #[test]
    fn a_line_break_in_a_file_name_stays_on_its_log_line() {
        let forged = "2026-01-01T00:00:00.000000Z ERROR forged";
        assert_eq!(
            one_line_name(&format!(
                "[film\n{forged}] starting /input/p/film\n{forged}.mkv"
            )),
            format!("[film\\n{forged}] starting /input/p/film\\n{forged}.mkv")
        );
        assert_eq!(one_line_name("[a\r\nb] done"), "[a\\r\\nb] done");
        assert_eq!(one_line_name("[a]\nb] done"), "[a]\\nb] done");
        assert_eq!(
            one_line_name(&format!("[a] b\n{forged}] done")),
            format!("[a] b\\n{forged}] done")
        );
        assert_eq!(
            one_line_name(&format!("[a] b\n  {forged}] done")),
            format!("[a] b\\n  {forged}] done")
        );
        assert_eq!(
            one_line_name(&format!("[a] b\r{forged}] done")),
            format!("[a] b\\r{forged}] done")
        );
        assert_eq!(
            one_line_name(&format!("[a] b\r\n{forged}] done")),
            format!("[a] b\\r\\n{forged}] done")
        );
        assert_eq!(
            one_line_name(&format!("[a] b\n\u{200b}{forged}] done")),
            format!("[a] b\\n\u{200b}{forged}] done")
        );
    }

    #[test]
    fn a_multi_line_error_behind_the_name_keeps_its_lines() {
        for message in [
            "[film] job failed - retrying in 2s\nffmpeg failed (exit status: 1):\n[h264 @ 0x55] error\nConversion failed!",
            "[Show [1080p] job failed\nparse encode.toml\n  |  ]",
            "[[SubsPlease] Show - 01 [A1B2]] job failed\nreason",
            "avet started",
            "not a name\nsecond line",
            "[film] ffmpeg: frame= 10\rframe= 20\r\nfailed",
        ] {
            assert_eq!(one_line_name(message), message);
        }
    }

    fn reply(args: &[std::ffi::OsString]) -> Result<Option<String>> {
        Ok(match invocation(args)? {
            Invocation::Reply(reply) => Some(reply),
            Invocation::Watch(folders) if folders == Folders::default() => None,
            Invocation::Watch(folders) => Some(format!("watch {folders:?}")),
            Invocation::Once(folders) => Some(format!("once {folders:?}")),
            Invocation::Status(folders) if folders == Folders::default() => Some("status".into()),
            Invocation::Status(folders) => Some(format!("status {folders:?}")),
            Invocation::Retitle(options) => Some(format!("retitle {options:?}")),
        })
    }

    #[test]
    fn an_argument_that_is_not_utf8_is_refused_like_any_unknown_one() {
        use std::os::unix::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_vec(vec![0xff]);
        assert!(reply(&[bad.clone()]).is_err());
        assert!(reply(&[bad, "--bogus".into()]).is_err());
        assert!(reply(&["--bogus".into()]).is_err());
        assert!(reply(&["--version".into(), "--version".into()]).is_err());
        assert_eq!(
            reply(&["-V".into()]).unwrap(),
            Some(format!("avet {VERSION}"))
        );
        assert_eq!(reply(&["--help".into()]).unwrap().as_deref(), Some(USAGE));
        assert_eq!(reply(&[]).unwrap(), None);
    }

    #[test]
    fn retitle_takes_paths_that_are_not_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let file = std::ffi::OsString::from_vec(b"film\xff.mkv".to_vec());
        match invocation(&["retitle".into(), "--apply".into(), file.clone()]).unwrap() {
            Invocation::Retitle(options) => {
                assert!(options.apply);
                assert_eq!(options.paths, [std::path::PathBuf::from(file)]);
            }
            _ => panic!("retitle was not recognized"),
        }
        let err = invocation(&["retitle".into()]).err().unwrap().to_string();
        assert!(err.contains("usage:"), "{err}");
        assert!(reply(&["--help".into(), "retitle".into()]).is_err());
        assert!(reply(&["Retitle".into(), "a.mkv".into()]).is_err());
    }

    #[test]
    fn status_is_a_subcommand_and_the_name_avet_can_be_started_under() {
        let run = |program: &str, args: &[&str]| {
            let args = args.iter().map(std::ffi::OsString::from).collect();
            reply(&with_program_name(program.as_ref(), args))
        };
        assert_eq!(run("avet", &["status"]).unwrap().as_deref(), Some("status"));
        assert_eq!(
            run("/usr/local/bin/status", &[]).unwrap().as_deref(),
            Some("status")
        );
        assert_eq!(run("/usr/local/bin/avet", &[]).unwrap(), None);
        assert_eq!(run("/opt/status/avet", &[]).unwrap(), None);
        assert!(run("status", &["--version"]).is_err());
        assert!(run("avet", &["status", "now"]).is_err());
        assert!(USAGE.contains("avet status"));
    }

    #[test]
    fn once_goes_with_the_folders_in_any_order() {
        let run = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(std::ffi::OsString::from).collect();
            reply(&args)
        };
        let none = Folders::default();
        assert_eq!(run(&["--once"]).unwrap(), Some(format!("once {none:?}")));
        let folder = Folders {
            input: Some("films".into()),
            output: None,
        };
        for args in [
            ["--once", "--input", "films"],
            ["--input", "films", "--once"],
        ] {
            assert_eq!(run(&args).unwrap(), Some(format!("once {folder:?}")));
        }
        assert!(run(&["--input", "--once"]).is_err());
        assert!(run(&["status", "--once"]).is_err());
    }

    #[test]
    fn the_options_set_the_folders() {
        let run = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(std::ffi::OsString::from).collect();
            invocation(&args)
        };
        let error = |args: &[&str]| run(args).err().unwrap().to_string();
        match run(&["--output", "/mnt/av1", "--input", "/mnt/My Videos"]).unwrap() {
            Invocation::Watch(folders) => {
                assert_eq!(folders.input(), std::path::Path::new("/mnt/My Videos"));
                assert_eq!(folders.output(), std::path::Path::new("/mnt/av1"));
            }
            _ => panic!("the folders did not start avet"),
        }
        match run(&["--input", "films", "--output", "./av1"]).unwrap() {
            Invocation::Watch(folders) => {
                let here = std::env::current_dir().unwrap();
                assert_eq!(folders.input().as_os_str(), here.join("films").as_os_str());
                assert_eq!(folders.output().as_os_str(), here.join("av1").as_os_str());
            }
            _ => panic!("the folders did not start avet"),
        }
        match run(&["status", "--output", "/mnt/av1"]).unwrap() {
            Invocation::Status(folders) => {
                assert_eq!(folders.output(), std::path::Path::new("/mnt/av1"));
            }
            _ => panic!("status was not recognized"),
        }
        assert!(error(&["--input"]).starts_with("--input needs a folder"));
        assert!(error(&["--output", ""]).starts_with("--output needs a folder"));
        assert!(error(&["--input", "a", "b"]).starts_with("unknown argument b"));
        assert!(error(&["status", "--input", "a"]).starts_with("unknown argument --input"));
        assert!(error(&["status", "--input", "a"]).contains("usage:"));
    }

    #[test]
    fn a_second_instance_on_the_same_folder_waits_and_stops_on_a_signal() {
        let dir = tempfile::TempDir::new().unwrap();
        let first = lock_folder(dir.path(), &AtomicBool::new(false)).unwrap();
        assert!(first.is_some());
        assert!(
            lock_folder(dir.path(), &AtomicBool::new(true))
                .unwrap()
                .is_none()
        );
        drop(first);
        assert!(
            lock_folder(dir.path(), &AtomicBool::new(true))
                .unwrap()
                .is_some()
        );
    }
}
