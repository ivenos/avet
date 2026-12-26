use super::*;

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
fn a_rejected_profile_is_transient_through_the_real_path() {
    let dir = tempfile::TempDir::new().unwrap();
    let toml = dir.path().join("encode.toml");
    std::fs::write(&toml, "encoder = \"svt-av1\"\n[avet]\nscale = 0\n").unwrap();

    let ctx = JobContext {
        input_dir: dir.path().to_path_buf(),
        output_dir: dir.path().join("output"),
        poll: std::time::Duration::from_secs(60),
    };
    let job = Job {
        encode_toml: toml,
        source_file: dir.path().join("film.mkv"),
        rel_dir: PathBuf::new(),
        delivered: false,
    };
    let err = run(&job, &ctx).unwrap_err();
    assert!(format!("{err:#}").contains("avet.scale"), "got: {err:#}");
    assert!(is_transient(&err), "got: {err:#}");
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

fn counted(temp: &TempDir) -> Option<String> {
    std::fs::read_to_string(&temp.attempts_path).ok()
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
