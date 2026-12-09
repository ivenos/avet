mod audio;
mod av1;
mod config;
mod crop;
mod encode;
mod ext;
mod ffms2;
mod hdr;
mod hevc;
mod interlace;
mod job;
mod mkv;
mod provenance;
mod resume;
mod retitle;
mod scanner;
mod scene;
#[cfg(test)]
mod schema;
mod subtitle;
mod target_quality;
mod title;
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

const VERSION: &str = match option_env!("AVET_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => "dev",
};

const USAGE: &str = "usage: avet [--version | --help]
       avet retitle [--profile PROFILE] [--apply] PATH...
avet watches INPUT_DIR (./input) and writes to OUTPUT_DIR (./output).
avet retitle names the audio and subtitle tracks of the .mkv files in PATH by the title templates of PROFILE, a profile folder or its encode.toml, or by the default ones. It prints each new title and writes it with --apply.";

enum Invocation {
    Watch,
    Reply(String),
    Retitle(retitle::Options),
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match invocation(&args)? {
        Invocation::Watch => {}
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
    }
    init_logging();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !hdr::EXPECTED_PANIC.get() {
            default_hook(info);
        }
    }));

    let input_dir = env_path("INPUT_DIR", "./input");
    let output_dir = env_path("OUTPUT_DIR", "./output");
    let poll_interval = env_u64("POLL_INTERVAL", 60).clamp(1, u32::MAX.into());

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
    let Some(_lock) = lock_output(&output_dir, &shutdown)? else {
        return Ok(());
    };

    loop {
        let scanned = scanner::scan(&input_dir, &output_dir).map(|jobs| {
            jobs.into_iter()
                .filter(|j| job::RETRIES.due(j))
                .collect::<Vec<_>>()
        });
        match scanned {
            Err(e) => tracing::error!("scanner error: {e:#}"),
            Ok(jobs) if jobs.is_empty() => {
                tracing::debug!("no jobs - sleeping {poll_interval}s");
            }
            Ok(jobs) => {
                tracing::info!("{} job(s) queued", jobs.len());
                for j in &jobs {
                    if shutdown.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    let stem = j.stem();
                    if j.delivered {
                        if let Err(e) = job::finish_delivery(j, &ctx) {
                            scanner::report(format!(
                                "[{stem}] output is in place, but archiving the source failed: {e:#}"
                            ));
                        }
                        continue;
                    }
                    let profile = resume::profile_id(&j.encode_toml);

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

fn invocation(args: &[std::ffi::OsString]) -> Result<Invocation> {
    match args {
        [] => Ok(Invocation::Watch),
        [a] if a == "--version" || a == "-V" => Ok(Invocation::Reply(format!("avet {VERSION}"))),
        [a] if a == "--help" || a == "-h" => Ok(Invocation::Reply(USAGE.into())),
        [a, rest @ ..] if a == "retitle" => retitle::Options::parse(rest)
            .map(Invocation::Retitle)
            .map_err(|e| anyhow::anyhow!("{e}\n{USAGE}")),
        _ => {
            let args: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
            anyhow::bail!(
                "avet takes no argument other than --version, --help or retitle, got: {}\n{USAGE}",
                args.join(" ")
            );
        }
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
                ext::exit_with_tools(130);
            }
            job::ATTEMPTS.stop_requested();
            tracing::info!("signal received - finishing the current job, then stopping");
        }
    });

    flag
}

/// A second instance would encode the same files into the same chunks, so it waits.
fn lock_output(
    output_dir: &std::path::Path,
    shutdown: &AtomicBool,
) -> Result<Option<std::fs::File>> {
    let path = output_dir.join(".avet.lock");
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
                    output_dir.display()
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
    use std::io::IsTerminal;

    let filter = log_filter(std::env::var("RUST_LOG").ok());

    let name_length = std::env::var("LOG_NAME_LENGTH").ok();
    let max = name_length
        .as_deref()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0);
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_ansi(std::io::stdout().is_terminal())
        .fmt_fields(ShortNames(max))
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
            "OUTPUT_DIR {} is inside INPUT_DIR {}",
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
            Invocation::Watch => None,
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
    fn retitle_is_the_one_subcommand_and_takes_paths_that_are_not_utf8() {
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
    fn a_second_instance_on_the_same_output_waits_and_stops_on_a_signal() {
        let dir = tempfile::TempDir::new().unwrap();
        let first = lock_output(dir.path(), &AtomicBool::new(false)).unwrap();
        assert!(first.is_some());
        assert!(
            lock_output(dir.path(), &AtomicBool::new(true))
                .unwrap()
                .is_none()
        );
        drop(first);
        assert!(
            lock_output(dir.path(), &AtomicBool::new(true))
                .unwrap()
                .is_some()
        );
    }
}
