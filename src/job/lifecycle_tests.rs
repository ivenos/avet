use super::*;

const POLL: std::time::Duration = std::time::Duration::from_secs(60);

#[test]
fn archiving_never_overwrites_an_earlier_source() {
    let dir = tempfile::TempDir::new().unwrap();
    let first = dir.path().join("Episode 01.mkv");

    assert_eq!(free_path(&first).unwrap(), first);

    std::fs::write(&first, b"season 1").unwrap();
    let second = free_path(&first).unwrap();
    assert_eq!(second, dir.path().join("Episode 01.2.mkv"));

    std::fs::write(&second, b"season 2").unwrap();
    assert_eq!(
        free_path(&first).unwrap(),
        dir.path().join("Episode 01.3.mkv")
    );

    assert_eq!(std::fs::read(&first).unwrap(), b"season 1");
}

#[test]
fn archiving_a_source_with_the_longest_name_finds_a_free_one() {
    let dir = tempfile::TempDir::new().unwrap();
    let first = dir.path().join(format!("{}.mkv", "ä".repeat(125)));
    std::fs::write(&first, b"first").unwrap();

    let second = free_path(&first).unwrap();
    assert!(second.file_name().unwrap().len() <= 255);
    assert!(second.to_string_lossy().ends_with(".2.mkv"));
    std::fs::write(&second, b"second").unwrap();
}

#[test]
fn archiving_the_last_episode_removes_its_empty_folders_but_not_the_profile() {
    let dir = tempfile::TempDir::new().unwrap();
    let profile = dir.path().join("input").join("p");
    let season = profile.join("Show").join("Season 1");
    std::fs::create_dir_all(&season).unwrap();
    std::fs::write(profile.join("encode.toml"), b"").unwrap();
    std::fs::write(season.join("Episode 01.mkv"), b"e1").unwrap();
    std::fs::write(season.join("Episode 02.mkv"), b"e2").unwrap();

    let ctx = JobContext {
        input_dir: dir.path().join("input"),
        output_dir: dir.path().join("output"),
        poll: POLL,
    };
    let job = |name: &str| Job {
        encode_toml: profile.join("encode.toml"),
        source_file: season.join(name),
        rel_dir: PathBuf::from("Show/Season 1"),
        delivered: false,
    };

    archive_source(&job("Episode 01.mkv"), &ctx).unwrap();
    assert!(
        season.is_dir(),
        "a folder still holding a video was removed"
    );

    archive_source(&job("Episode 02.mkv"), &ctx).unwrap();
    assert!(!profile.join("Show").exists());
    assert!(profile.is_dir());
    let archived = ctx.input_dir.join("processed/Show/Season 1");
    assert_eq!(
        std::fs::read(archived.join("Episode 02.mkv")).unwrap(),
        b"e2"
    );
}

#[test]
fn the_archiving_a_stop_cut_short_is_finished_on_a_later_scan() {
    let dir = tempfile::TempDir::new().unwrap();
    let profile = dir.path().join("input").join("p");
    std::fs::create_dir_all(&profile).unwrap();
    let source = profile.join("film.mkv");
    std::fs::write(&source, b"video").unwrap();

    let ctx = JobContext {
        input_dir: dir.path().join("input"),
        output_dir: dir.path().join("output"),
        poll: POLL,
    };
    let job = Job {
        encode_toml: profile.join("encode.toml"),
        source_file: source.clone(),
        rel_dir: PathBuf::new(),
        delivered: true,
    };
    let temp = TempDir::for_video(&job.output_dir(&ctx.output_dir), "film");
    temp.claim_source(&source, "film").unwrap();
    std::fs::write(temp.chunk_path("00001"), b"chunk").unwrap();
    temp.mark_delivered(false).unwrap();

    let processed = ctx.input_dir.join("processed");
    std::fs::write(&processed, b"a file where the folder belongs").unwrap();
    assert!(finish_delivery(&job, &ctx).is_err());
    assert!(source.exists() && temp.awaits_archiving(&source));
    assert!(
        !RETRIES.due(&job),
        "archiving that failed is tried again on the very next scan"
    );
    assert!(RETRIES.due_at(&job, Instant::now() + POLL));

    std::fs::remove_file(&processed).unwrap();
    finish_delivery(&job, &ctx).unwrap();
    assert_eq!(std::fs::read(processed.join("film.mkv")).unwrap(), b"video");
    assert!(!source.exists() && !temp.path.exists());
    assert!(RETRIES.due(&job));
}

#[test]
fn a_part_name_that_is_a_symlink_is_replaced_and_its_target_spared() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().unwrap();
    let (source, part, other) = (
        dir.path().join("film.mkv"),
        dir.path().join("film.mkv.part"),
        dir.path().join("other.mkv"),
    );
    std::fs::write(&source, b"video").unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o640)).unwrap();
    std::fs::write(&other, b"finished encode").unwrap();
    std::os::unix::fs::symlink(&other, &part).unwrap();

    copy_to_new(&source, &part).unwrap();
    assert!(!part.is_symlink());
    assert_eq!(std::fs::read(&part).unwrap(), b"video");
    assert_eq!(
        std::fs::metadata(&part).unwrap().permissions().mode() & 0o7777,
        0o640
    );
    assert_eq!(std::fs::read(&other).unwrap(), b"finished encode");

    std::fs::write(
        &part,
        b"the rest of an aborted copy, longer than the source",
    )
    .unwrap();
    copy_to_new(&source, &part).unwrap();
    assert_eq!(std::fs::read(&part).unwrap(), b"video");
}

#[test]
fn only_an_original_already_gone_leaves_its_copy_in_place() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().unwrap();
    let (gone, kept) = (dir.path().join("gone.mkv"), dir.path().join("kept.mkv"));
    std::fs::write(&kept, b"video").unwrap();
    remove_original(&gone, &kept).unwrap();
    assert_eq!(std::fs::read(&kept).unwrap(), b"video");

    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    let (source, copy) = (locked.join("film.mkv"), dir.path().join("copy.mkv"));
    std::fs::write(&source, b"video").unwrap();
    std::fs::write(&copy, b"video").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let result = remove_original(&source, &copy);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if result.is_ok() {
        return; // running as root, where the folder's mode stops nobody
    }
    assert!(source.exists() && !copy.exists());
}

#[test]
fn publishing_replaces_nothing_but_an_empty_leftover_or_a_dangling_link() {
    let dir = tempfile::TempDir::new().unwrap();
    let (from, to) = (dir.path().join("muxed.mkv"), dir.path().join("film.mkv"));

    std::fs::write(&from, b"encode").unwrap();
    publish(&from, &to, "film").unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), b"encode");
    assert!(!from.exists());

    std::fs::write(&from, b"second").unwrap();
    std::fs::write(&to, b"").unwrap();
    publish(&from, &to, "film").unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), b"second");
    assert!(!from.exists());

    std::fs::write(&from, b"third").unwrap();
    std::fs::remove_file(&to).unwrap();
    std::os::unix::fs::symlink(dir.path().join("nothing"), &to).unwrap();
    publish(&from, &to, "film").unwrap();
    assert!(!to.is_symlink());
    assert_eq!(std::fs::read(&to).unwrap(), b"third");

    std::fs::write(&from, b"fourth").unwrap();
    std::fs::write(&to, b"").unwrap();
    rename_unless_finished(&from, &to).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), b"fourth");

    std::fs::write(&from, b"encode").unwrap();
    std::fs::write(&to, b"someone else's").unwrap();
    let err = publish(&from, &to, "film").unwrap_err();
    assert!(
        format!("{err:#}").contains("output already exists"),
        "{err:#}"
    );
    assert!(!is_transient(&err));
    assert_eq!(std::fs::read(&to).unwrap(), b"someone else's");
    assert!(from.exists());

    let err = rename_unless_finished(&from, &to).unwrap_err();
    assert!(
        format!("{err:#}").contains("output already exists"),
        "{err:#}"
    );
    assert_eq!(std::fs::read(&to).unwrap(), b"someone else's");
    assert!(from.exists());
}

#[test]
fn an_output_that_cannot_be_examined_is_not_replaced() {
    let dir = tempfile::TempDir::new().unwrap();
    let (from, to) = (dir.path().join("muxed.mkv"), dir.path().join("film.mkv"));
    std::fs::write(&from, b"encode").unwrap();
    std::os::unix::fs::symlink(&to, &to).unwrap();

    assert!(publish(&from, &to, "film").is_err());
    assert!(rename_unless_finished(&from, &to).is_err());
    assert!(to.is_symlink());
    assert_eq!(std::fs::read(&from).unwrap(), b"encode");
}

#[test]
fn a_source_that_disappears_mid_wait_is_transient() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("film.mkv");
    std::fs::write(&path, b"data").unwrap();

    let gone = path.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        std::fs::remove_file(&gone).unwrap();
    });

    let err = wait_for_stable(&path, "film").unwrap_err();
    assert!(is_transient(&err), "got: {err:#}");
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
