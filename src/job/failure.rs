use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use super::JobContext;
use super::deliver::format_duration;
use crate::resume::TempDir;
use crate::scanner::Job;

/// Clears on its own or on the user's next edit: retried, never marked `.failed`.
#[derive(Debug)]
pub struct Transient;

impl std::fmt::Display for Transient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "clears on its own")
    }
}

impl std::error::Error for Transient {}

/// A tool ended by a signal from outside, which is also how the out-of-memory killer ends one.
#[derive(Debug)]
pub struct Killed;

impl std::fmt::Display for Killed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "stopped from outside")
    }
}

impl std::error::Error for Killed {}

/// `downcast_ref`, not `chain()`: a `.context()` value is not a link there. ENOSPC too.
pub fn is_transient(err: &anyhow::Error) -> bool {
    use std::io::ErrorKind::*;
    if err.downcast_ref::<Transient>().is_some() {
        return true;
    }
    err.chain().filter_map(io_kind).any(|kind| {
        matches!(
            kind,
            StorageFull
                | QuotaExceeded
                | TimedOut
                | StaleNetworkFileHandle
                | NotConnected
                | HostUnreachable
                | NetworkUnreachable
                | NetworkDown
                | ConnectionReset
                | ConnectionAborted
        )
    })
}

/// rabbit_av1 keeps the kind of an I/O error, but not the error as its source.
fn io_kind(cause: &(dyn std::error::Error + 'static)) -> Option<std::io::ErrorKind> {
    match cause.downcast_ref::<std::io::Error>() {
        // std has no kind of its own for it.
        Some(io) if io.raw_os_error() == Some(libc::EHOSTDOWN) => {
            Some(std::io::ErrorKind::HostUnreachable)
        }
        Some(io) => Some(io.kind()),
        None => cause.downcast_ref::<rabbit_av1::Error>()?.io_kind(),
    }
}

/// When a job that failed for a reason that clears on its own is tried again: a poll interval
/// later, then two, then four, at most `MAX_RETRY_POLLS`. An edit of encode.toml ends the wait.
pub struct Retries(Mutex<std::collections::BTreeMap<PathBuf, Retry>>);

pub static RETRIES: Retries = Retries(Mutex::new(std::collections::BTreeMap::new()));

const MAX_RETRY_POLLS: u32 = 60;

struct Retry {
    failures: u32,
    due: Instant,
    profile: Option<String>,
}

impl Retries {
    fn state(&self) -> MutexGuard<'_, std::collections::BTreeMap<PathBuf, Retry>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn due(&self, job: &Job) -> bool {
        self.due_at(job, Instant::now())
    }

    pub(super) fn due_at(&self, job: &Job, now: Instant) -> bool {
        self.state().get(&job.source_file).is_none_or(|r| {
            now >= r.due || r.profile != crate::resume::profile_id(&job.encode_toml)
        })
    }

    pub(super) fn failed(
        &self,
        job: &Job,
        profile: Option<&str>,
        poll: std::time::Duration,
        now: Instant,
    ) -> std::time::Duration {
        let mut state = self.state();
        let before = state
            .get(&job.source_file)
            .filter(|r| r.profile.as_deref() == profile)
            .map_or(0, |r| r.failures);
        let wait = poll * (1u32 << before.min(6)).min(MAX_RETRY_POLLS);
        state.insert(
            job.source_file.clone(),
            Retry {
                failures: before + 1,
                due: now + wait,
                profile: profile.map(str::to_owned),
            },
        );
        wait
    }

    pub fn clear(&self, job: &Job) {
        self.state().remove(&job.source_file);
    }
}

const MAX_UNRETURNED_STARTS: u32 = 3;

/// Starts of a job that never returned, counted in its temp dir. Only avet dying with the job leaves one.
pub struct Attempts(Mutex<AttemptState>);

pub static ATTEMPTS: Attempts = Attempts::new();

struct AttemptState {
    stopping: bool,
    /// The running job's counter file and its value before this start.
    current: Option<(PathBuf, u32)>,
}

pub(super) struct Attempt<'a> {
    attempts: &'a Attempts,
    path: PathBuf,
    pub(super) counts: bool,
}

impl Attempts {
    const fn new() -> Self {
        Attempts(Mutex::new(AttemptState {
            stopping: false,
            current: None,
        }))
    }

    fn state(&self) -> MutexGuard<'_, AttemptState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn start(&self, temp: &TempDir) -> Result<Attempt<'_>> {
        let path = temp.attempts_path.clone();
        let mut state = self.state();
        let before: u32 = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        if before >= MAX_UNRETURNED_STARTS {
            // Deleting .failed has to give the file a fresh start.
            let _ = std::fs::remove_file(&path);
            bail!(
                "avet or one of its tools was stopped {before} times in a row while working on this \
                 file, without finishing or failing it. Something takes the job down, such as a crash \
                 in a decoder or the out-of-memory killer; the log before each stop shows how far it got."
            );
        }
        if !state.stopping {
            crate::resume::write_atomic(&path, (before + 1).to_string().as_bytes())
                .context("count the start of the job")?;
            state.current = Some((path.clone(), before));
        }
        Ok(Attempt {
            attempts: self,
            path,
            counts: false,
        })
    }

    pub(super) fn stopping(&self) -> bool {
        self.state().stopping
    }

    /// A start that finished a chunk doesn't count, as the next one goes on after it.
    pub(super) fn progressed(&self) {
        if let Some((path, _)) = self.state().current.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// `docker stop` kills what still runs once its timeout is up, which is no crash.
    pub fn stop_requested(&self) {
        let mut state = self.state();
        state.stopping = true;
        if let Some((path, before)) = state.current.take() {
            let _ = crate::resume::write_atomic(&path, before.to_string().as_bytes());
        }
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let mut state = self.attempts.state();
        state.current = None;
        // Ctrl-C reaches the tools of a terminal's process group along with avet.
        if !self.counts || state.stopping {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn handle_failure(
    job: &Job,
    ctx: &JobContext,
    stem: &str,
    err: &anyhow::Error,
    shutting_down: bool,
    profile: Option<&str>,
) {
    let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), stem);
    // A source replaced or gone mid-job is no verdict on the file now in its place.
    let source_moved = !job.source_file.exists()
        || (temp.recorded_id().is_some() && !temp.source_unchanged(&job.source_file));

    let retried = shutting_down
        || source_moved
        || is_transient(err)
        || !mark_failed(job, &temp, stem, err, profile);
    crate::status::failed(&reason(err), retried);
    if !source_moved {
        temp.remove_unfinished_chunks();
    }
    // Still loud - a typo in encode.toml has to be seen - but not a verdict on the file.
    if retried {
        for path in [
            &temp.mux_path,
            &temp.tracks_path,
            &temp.video_path,
            &temp.path.join("realigned.mkv"),
            &temp.remux_path.with_extension("mkv.part"),
        ] {
            let _ = std::fs::remove_file(path);
        }
        let wait = if shutting_down {
            ctx.poll
        } else {
            RETRIES.failed(job, profile, ctx.poll, Instant::now())
        };
        tracing::error!(
            "[{stem}] job failed - retrying {}\n{}",
            retry_when(wait, ctx.poll),
            reason(err)
        );
    } else {
        RETRIES.clear(job);
        tracing::error!(
            "[{stem}] job failed - the source stays, {} keeps the reason\n{err:#}",
            temp.failed_path.display()
        );
        crate::notify::failed(&job.name(), &reason(err));
    }
}

fn mark_failed(
    job: &Job,
    temp: &TempDir,
    stem: &str,
    err: &anyhow::Error,
    profile: Option<&str>,
) -> bool {
    let marked = temp.create_dirs().and_then(|()| {
        if temp.recorded_id().is_none()
            && let Err(e) = crate::resume::source_id(&job.source_file)
                .and_then(|id| crate::resume::write_atomic(&temp.source_id_path, id.as_bytes()))
        {
            tracing::warn!("[{stem}] could not record source path: {e:#}");
        }
        let _ = std::fs::remove_file(&temp.failed_profile_path);
        if let Some(profile) = profile
            && let Err(e) =
                crate::resume::write_atomic(&temp.failed_profile_path, profile.as_bytes())
        {
            tracing::warn!("[{stem}] could not record the profile of the failure: {e:#}");
        }
        crate::resume::write_atomic(&temp.failed_path, format!("{err:#}").as_bytes())
    });
    if let Err(e) = &marked {
        tracing::warn!("[{stem}] could not write failure marker: {e:#}");
    }
    marked.is_ok()
}

pub(super) fn reason(err: &anyhow::Error) -> String {
    let marker = Transient.to_string();
    err.chain()
        .map(ToString::to_string)
        .filter(|link| *link != marker)
        .collect::<Vec<_>>()
        .join(": ")
}

fn retry_when(wait: std::time::Duration, poll: std::time::Duration) -> String {
    if wait > poll {
        format!("in {}", format_duration(wait.as_secs()))
    } else {
        "on the next scan".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counted(temp: &TempDir) -> Option<String> {
        std::fs::read_to_string(&temp.attempts_path).ok()
    }

    const POLL: std::time::Duration = std::time::Duration::from_secs(60);

    #[test]
    fn transient_survives_both_construction_orders() {
        // As a context on a real error, which is how a bad profile is reported.
        let as_context = Err::<(), _>(anyhow::anyhow!("parse encode.toml"))
            .context(Transient)
            .unwrap_err();
        assert!(is_transient(&as_context));

        // As the base error, which is how wait_for_stable reports an unfinished copy.
        let as_base = anyhow::Error::new(Transient).context("file is empty or missing");
        assert!(is_transient(&as_base));

        let wrapped = Err::<(), _>(as_base).context("run job").unwrap_err();
        assert!(is_transient(&wrapped));
    }

    #[test]
    fn a_timeout_and_a_full_disk_are_transient_but_an_encoder_failure_is_not() {
        let timeout = anyhow::Error::new(Transient).context("ffprobe did not finish within 120s");
        assert!(is_transient(&timeout.context("HDR detection")));

        let disk_full = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::StorageFull))
            .context("write chunk");
        assert!(is_transient(&disk_full));

        let real = anyhow::anyhow!("encoder exited with status 1");
        assert!(!is_transient(&real.context("encode chunk 3")));
    }

    #[test]
    fn a_full_disk_under_the_film_grain_is_transient_but_a_broken_chunk_is_not() {
        let disk_full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        let written = anyhow::Error::new(rabbit_av1::Error::from(disk_full));
        assert!(is_transient(&written.context("write the film grain")));

        let broken = rabbit_av1::Error::new(rabbit_av1::ErrorKind::InvalidBitstream, "truncated");
        assert!(!is_transient(&anyhow::Error::new(broken)));
    }

    #[test]
    fn the_retry_log_leaves_the_transient_marker_out() {
        let config = anyhow::anyhow!("unknown field `corp`")
            .context("parse encode.toml")
            .context(Transient);
        assert_eq!(reason(&config), "parse encode.toml: unknown field `corp`");
        let copy = anyhow::Error::new(Transient).context("file is empty or missing");
        assert_eq!(reason(&copy), "file is empty or missing");
    }

    #[test]
    fn a_tool_that_does_not_start_and_a_share_that_went_away_are_retried() {
        let missing = crate::ext::spawn(
            &mut std::process::Command::new("/nonexistent/SvtAv1EncApp"),
            "encoder",
        )
        .unwrap_err();
        assert!(is_transient(&missing), "got: {missing:#}");

        let stale = anyhow::Error::new(std::io::Error::from(
            std::io::ErrorKind::StaleNetworkFileHandle,
        ))
        .context("read done.json");
        assert!(is_transient(&stale), "got: {stale:#}");
        let host_down = anyhow::Error::new(std::io::Error::from_raw_os_error(libc::EHOSTDOWN))
            .context("read done.json");
        assert!(is_transient(&host_down), "got: {host_down:#}");
        let denied = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            .context("read done.json");
        assert!(!is_transient(&denied), "got: {denied:#}");
    }

    #[test]
    fn three_starts_in_a_row_that_never_returned_lock_the_file_out() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp = TempDir::for_video(dir.path(), "film");
        temp.create_dirs().unwrap();
        let attempts = Attempts::new();

        // A job that returns, with an error or without, breaks the row.
        std::mem::forget(attempts.start(&temp).unwrap());
        drop(attempts.start(&temp).unwrap());
        assert_eq!(counted(&temp), None);

        for _ in 0..3 {
            std::mem::forget(attempts.start(&temp).unwrap());
        }
        assert_eq!(counted(&temp).as_deref(), Some("3"));
        let Err(err) = attempts.start(&temp) else {
            panic!("a fourth start was let through")
        };
        assert!(
            format!("{err:#}").contains("stopped 3 times in a row"),
            "got: {err:#}"
        );
        assert!(!is_transient(&err), "got: {err:#}");

        // Once the user deletes .failed, the file starts over.
        std::mem::forget(attempts.start(&temp).unwrap());
        assert_eq!(counted(&temp).as_deref(), Some("1"));
    }

    #[test]
    fn a_start_that_finished_a_chunk_breaks_the_row() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp = TempDir::for_video(dir.path(), "film");
        temp.create_dirs().unwrap();
        let attempts = Attempts::new();

        for _ in 0..2 {
            std::mem::forget(attempts.start(&temp).unwrap());
        }
        let running = attempts.start(&temp).unwrap();
        attempts.progressed();
        std::mem::forget(running);
        assert_eq!(counted(&temp), None);

        std::mem::forget(attempts.start(&temp).unwrap());
        assert_eq!(counted(&temp).as_deref(), Some("1"));
    }

    #[test]
    fn a_stop_avet_was_told_about_is_no_crash() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp = TempDir::for_video(dir.path(), "film");
        temp.create_dirs().unwrap();
        let attempts = Attempts::new();

        std::mem::forget(attempts.start(&temp).unwrap());
        let running = attempts.start(&temp).unwrap();
        assert_eq!(counted(&temp).as_deref(), Some("2"));

        // SIGTERM, then docker stop's SIGKILL once its timeout is up.
        attempts.stop_requested();
        std::mem::forget(running);
        assert_eq!(counted(&temp).as_deref(), Some("1"));

        // A job that begins after the signal is not counted either.
        std::mem::forget(attempts.start(&temp).unwrap());
        assert_eq!(counted(&temp).as_deref(), Some("1"));
    }

    #[test]
    fn a_tool_killed_three_times_in_a_row_locks_the_file_out() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp = TempDir::for_video(dir.path(), "film");
        temp.create_dirs().unwrap();
        let attempts = Attempts::new();
        let killed = |attempts: &Attempts| {
            let mut attempt = attempts.start(&temp).unwrap();
            attempt.counts = true;
        };

        killed(&attempts);
        killed(&attempts);
        assert_eq!(counted(&temp).as_deref(), Some("2"));
        drop(attempts.start(&temp).unwrap());
        assert_eq!(counted(&temp), None);

        for _ in 0..3 {
            killed(&attempts);
        }
        let Err(err) = attempts.start(&temp) else {
            panic!("a fourth start was let through")
        };
        assert!(
            format!("{err:#}").contains("stopped 3 times in a row"),
            "got: {err:#}"
        );
        assert!(!is_transient(&err), "got: {err:#}");

        let attempts = Attempts::new();
        let mut attempt = attempts.start(&temp).unwrap();
        attempts.stop_requested();
        attempt.counts = true;
        drop(attempt);
        assert_eq!(counted(&temp), None);
    }

    #[test]
    fn a_failure_that_keeps_coming_back_is_tried_at_growing_intervals() {
        use std::time::Duration;
        let dir = tempfile::TempDir::new().unwrap();
        let toml = dir.path().join("encode.toml");
        std::fs::write(&toml, "encoder = \"svt-av1\"\n").unwrap();
        let job = Job {
            encode_toml: toml.clone(),
            source_file: dir.path().join("film.mkv"),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let retries = Retries(Mutex::new(std::collections::BTreeMap::new()));
        let (poll, start) = (Duration::from_secs(60), Instant::now());
        let profile = crate::resume::profile_id(&toml);

        assert!(retries.due_at(&job, start));
        let waits: Vec<u64> = (0..9)
            .map(|_| {
                retries
                    .failed(&job, profile.as_deref(), poll, start)
                    .as_secs()
                    / 60
            })
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert!(!retries.due_at(&job, start + Duration::from_secs(59 * 60)));
        assert!(retries.due_at(&job, start + Duration::from_secs(60 * 60)));

        std::fs::write(&toml, "encoder = \"svt-av1-hdr\"\n").unwrap();
        assert!(retries.due_at(&job, start));
        let fixed = crate::resume::profile_id(&toml);
        assert_eq!(retries.failed(&job, fixed.as_deref(), poll, start), poll);

        retries.clear(&job);
        assert!(retries.due_at(&job, start));
    }

    #[test]
    fn an_ordinary_failure_is_not_transient() {
        let err = Err::<(), _>(anyhow::anyhow!("encoder failed"))
            .context("chunk 00007")
            .unwrap_err();
        assert!(!is_transient(&err));
    }

    #[test]
    fn a_marker_is_written_only_for_a_job_that_really_failed() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("film.mkv"), b"data").unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: profile.join("encode.toml"),
            source_file: profile.join("film.mkv"),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let marker = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film").failed_path;

        let err = anyhow::anyhow!("encoder exited with status 1");
        handle_failure(&job, &ctx, "film", &err, true, None);
        assert!(!marker.exists(), "a shutdown wrote a failure marker");

        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::Error::new(Transient).context("ffprobe timed out"),
            false,
            None,
        );
        assert!(
            !marker.exists(),
            "a transient failure wrote a failure marker"
        );

        handle_failure(&job, &ctx, "film", &err, false, None);
        assert!(marker.exists(), "a real failure wrote no marker");
        assert!(
            std::fs::read_to_string(&marker)
                .unwrap()
                .contains("status 1")
        );
    }

    #[test]
    fn a_failure_whose_marker_cannot_be_written_waits_like_a_transient_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let show = dir.path().join("input").join("p").join("Show");
        std::fs::create_dir_all(&show).unwrap();
        std::fs::write(show.join("film.mkv"), b"data").unwrap();
        std::fs::create_dir_all(dir.path().join("output")).unwrap();
        std::fs::write(
            dir.path().join("output").join("Show"),
            b"a file where the folder belongs",
        )
        .unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: dir.path().join("input").join("p").join("encode.toml"),
            source_file: show.join("film.mkv"),
            rel_dir: PathBuf::from("Show"),
            delivered: false,
        };
        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::anyhow!("no video track found"),
            false,
            None,
        );
        assert!(
            !RETRIES.due(&job),
            "the job runs again on the very next scan"
        );
        assert!(RETRIES.due_at(&job, Instant::now() + POLL));
    }

    #[test]
    fn a_marker_holds_until_the_profile_it_was_written_under_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("film.mkv"), b"data").unwrap();
        let toml = profile.join("encode.toml");
        std::fs::write(
            &toml,
            "encoder = \"svt-av1\"\n[encoder_params]\nprest = 6\n",
        )
        .unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: toml.clone(),
            source_file: profile.join("film.mkv"),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film");

        let ran_under = crate::resume::profile_id(&toml);
        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::anyhow!("Unprocessed tokens: --prest"),
            false,
            ran_under.as_deref(),
        );
        assert!(temp.failed_path.exists());
        assert!(
            !temp.failed_under_another_profile(&toml),
            "the marker does not hold under its own profile"
        );

        std::fs::write(
            &toml,
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 6\n",
        )
        .unwrap();
        assert!(
            temp.failed_under_another_profile(&toml),
            "the fix of the profile did not lift the marker"
        );

        // A marker from before the record existed, or one the profile could not be read for, stays.
        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::anyhow!("no video track found"),
            false,
            None,
        );
        assert!(temp.failed_path.exists() && !temp.failed_profile_path.exists());
        assert!(!temp.failed_under_another_profile(&toml));

        temp.clear_failed();
        assert!(!temp.failed_path.exists());
    }

    #[test]
    fn a_source_replaced_mid_job_is_retried_and_not_locked_out() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        std::fs::create_dir_all(&profile).unwrap();
        let source = profile.join("film.mkv");
        std::fs::write(&source, b"first").unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: profile.join("encode.toml"),
            source_file: source.clone(),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film");
        temp.claim_source(&source, "film").unwrap();
        let claimed = temp.recorded_id();

        std::fs::write(&source, b"a longer replacement").unwrap();
        handle_failure(
            &job,
            &ctx,
            "film",
            &anyhow::anyhow!("the index does not match the source file"),
            false,
            None,
        );
        assert!(!temp.failed_path.exists(), "the replacement was locked out");
        assert_eq!(temp.recorded_id(), claimed);
    }

    #[test]
    fn a_failed_job_keeps_only_the_chunks_it_finished() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        std::fs::create_dir_all(&profile).unwrap();
        let source = profile.join("film.mkv");
        std::fs::write(&source, b"data").unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: profile.join("encode.toml"),
            source_file: source.clone(),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film");
        temp.claim_source(&source, "film").unwrap();
        std::fs::write(temp.chunk_path("00001"), b"finished").unwrap();
        std::fs::write(temp.chunk_path("00002"), b"cut").unwrap();
        crate::resume::DoneFile::load_or_create(&temp.done_path)
            .unwrap()
            .mark_done("00001", 24, 8)
            .unwrap();

        let err = anyhow::anyhow!("encoder exited with status 1");
        handle_failure(&job, &ctx, "film", &err, false, None);

        assert!(temp.chunk_path("00001").exists());
        assert!(!temp.chunk_path("00002").exists());
    }

    #[test]
    fn a_job_retried_after_a_full_disk_leaves_no_partial_remux_or_realigned_copy() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("input").join("p");
        std::fs::create_dir_all(&profile).unwrap();
        let source = profile.join("film.avi");
        std::fs::write(&source, b"data").unwrap();

        let ctx = JobContext {
            input_dir: dir.path().join("input"),
            output_dir: dir.path().join("output"),
            poll: POLL,
        };
        let job = Job {
            encode_toml: profile.join("encode.toml"),
            source_file: source.clone(),
            rel_dir: PathBuf::new(),
            delivered: false,
        };
        let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film");
        temp.claim_source(&source, "film").unwrap();
        let realigned = temp.path.join("realigned.mkv");
        let remux = temp.remux_path.with_extension("mkv.part");
        std::fs::write(&realigned, b"cut").unwrap();
        std::fs::write(&remux, b"cut").unwrap();

        let err = anyhow::Error::new(Transient).context("No space left on device");
        handle_failure(&job, &ctx, "film", &err, false, None);

        assert!(!realigned.exists());
        assert!(!remux.exists());
    }
}
