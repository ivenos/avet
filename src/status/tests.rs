use super::*;

fn state() -> State {
    State {
        version: "1.2.0".into(),
        input: "/input".into(),
        queue: Vec::new(),
        scanned: None,
        done: Vec::new(),
        job: None,
    }
}

fn entry(path: &str) -> (PathBuf, Queued) {
    let queued = Queued {
        name: file_name(Path::new(path)),
        profile: "movies".into(),
        bytes: 1000,
    };
    (path.into(), queued)
}

fn names(state: &State) -> Vec<String> {
    let snapshot = state.snapshot(Instant::now());
    snapshot.queue.into_iter().map(|q| q.name).collect()
}

fn resumed(chunks: usize, frames: u64, bytes: u64) -> Resumed {
    Resumed {
        chunks,
        frames,
        bytes,
    }
}

fn encoding(start: Instant) -> State {
    let mut state = state();
    state.begin(Path::new("/input/movies/film.mkv"), "film", 5000);
    state.encoding(4, 400, resumed(1, 100, 1000), 2, start);
    state
}

fn worker_starts(state: &mut State, id: usize, is_chunk: bool, frames_done: u64) {
    let worker = state.worker(Some(id)).unwrap();
    worker.view.chunk = id + 2;
    worker.view.frames = 100;
    worker.file = Some((id as u64, format!("/tmp/{id}.ivf").into()));
    worker.is_chunk = is_chunk;
    state.encoder_wrote(id, id as u64, frames_done, 300);
}

#[test]
fn a_snapshot_reads_back_as_it_was_written() {
    let start = Instant::now();
    let mut state = encoding(start);
    state.queue = vec![entry("/input/movies/next.mkv")];
    state.warning("[film] chunk 00002 floor unreachable, using crf 20\nsecond line");
    worker_starts(&mut state, 0, true, 50);
    state.finish(|name| Finished {
        name,
        failed: Some("no GPU".into()),
        retrying: true,
        ..Finished::default()
    });
    let snapshot = state.snapshot(start + Duration::from_secs(10));
    let job = snapshot.job.as_ref().unwrap();
    assert_eq!(job.name, "film.mkv");
    assert_eq!(job.warning, "chunk 00002 floor unreachable, using crf 20");
    assert_eq!((job.steps.len(), job.step), (5, 1));
    assert_eq!(snapshot.done[0].failed.as_deref(), Some("no GPU"));
    assert!(snapshot.done[0].retrying);

    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("status.json");
    write_snapshot(&file, &snapshot).unwrap();
    assert_eq!(read_snapshot(&file), Some(snapshot));
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "the scratch file is gone"
    );
}

#[test]
fn a_snapshot_that_is_missing_or_damaged_reads_as_none() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("status.json");
    assert_eq!(read_snapshot(&file), None);
    write_snapshot(&file, &state().snapshot(Instant::now())).unwrap();
    assert!(read_snapshot(&file).is_some());
    std::fs::write(&file, "{\"version\":").unwrap();
    assert_eq!(read_snapshot(&file), None);
}

#[test]
fn a_snapshot_is_written_again_only_when_it_changed_or_was_removed() {
    let dir = tempfile::TempDir::new().unwrap();
    let folder = dir.path().join("avet-1000");
    let file = folder.join("status.json");
    let idle = state().snapshot(Instant::now());
    let mut busy = idle.clone();
    busy.queued = 1;
    let mut written = Written::default();

    assert!(written.update(&file, &idle).unwrap());
    std::fs::write(&file, "untouched").unwrap();
    assert!(!written.update(&file, &idle).unwrap());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "untouched");

    assert!(written.update(&file, &busy).unwrap());
    assert_eq!(read_snapshot(&file), Some(busy.clone()));
    std::fs::remove_file(&file).unwrap();
    assert!(written.update(&file, &busy).unwrap());
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(written.update(&file, &busy).unwrap());
    assert_eq!(read_snapshot(&file), Some(busy));
}

#[test]
fn an_avet_runs_while_it_holds_the_lock_on_its_output_folder() {
    let dir = tempfile::TempDir::new().unwrap();
    let lock = dir.path().join(".avet.lock");
    let snapshot = dir.path().join("status.json");
    std::fs::write(&snapshot, "{}").unwrap();
    assert!(!runs(&lock, &snapshot), "no lock file");

    let held = std::fs::File::create(&lock).unwrap();
    assert!(!runs(&lock, &snapshot), "nobody holds it");
    held.lock().unwrap();
    assert!(runs(&lock, &snapshot));
    held.unlock().unwrap();
    assert!(!runs(&lock, &snapshot));
    held.try_lock().unwrap();
}

#[test]
fn a_snapshot_of_another_version_reads_with_the_fields_it_has() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("status.json");
    std::fs::write(
        &file,
        r#"{"version":"9.0","updated":50,"job":{"name":"a.mkv","later":1},"new":[]}"#,
    )
    .unwrap();
    let snapshot = read_snapshot(&file).unwrap();
    assert_eq!(snapshot.version, "9.0");
    assert_eq!(snapshot.job.unwrap().name, "a.mkv");
}

#[test]
fn the_snapshot_file_is_named_by_the_resolved_output_folder() {
    let dir = tempfile::TempDir::new().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::os::unix::fs::symlink(&a, dir.path().join("link")).unwrap();
    let direct = snapshot_path(&a).unwrap();
    assert_eq!(snapshot_path(&dir.path().join("link")).unwrap(), direct);
    assert_eq!(snapshot_path(&a.join("../a/.")).unwrap(), direct);
    assert_ne!(snapshot_path(&b).unwrap(), direct);
    assert!(direct.starts_with(std::env::temp_dir()));
    assert!(snapshot_path(&dir.path().join("missing")).is_err());
}

#[test]
fn the_snapshot_folder_has_to_belong_to_this_user_alone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::TempDir::new().unwrap();
    let own = dir.path().join("avet-1000");
    create_private(&own).unwrap();
    create_private(&own).unwrap();
    assert_eq!(
        std::fs::metadata(&own).unwrap().permissions().mode() & 0o777,
        0o700
    );

    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(create_private(&own).is_err());

    let link = dir.path().join("link");
    std::os::unix::fs::symlink(dir.path(), &link).unwrap();
    assert!(create_private(&link).is_err());
}

#[test]
fn progress_is_logged_every_five_minutes_while_a_job_encodes() {
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);
    let mut state = state();
    assert_eq!(state.progress_line(at(1000)), None);
    state.begin(Path::new("/input/movies/film.mkv"), "film", 5000);
    assert_eq!(state.progress_line(at(1000)), None, "still preparing");

    state.encoding(4, 400, resumed(1, 100, 1_048_576), 2, start);
    assert_eq!(state.progress_line(at(299)), None);
    state.chunk_done(None, 100, 2 * 1_048_576);
    assert_eq!(
        state.progress_line(at(300)).as_deref(),
        Some("[film] 50% - chunk 2/4 - 0.3 fps - 3.0 MB - 10m00s left")
    );
    assert_eq!(state.progress_line(at(301)), None);
    assert_eq!(state.progress_line(at(599)), None);
    state.chunk_done(None, 100, 1_048_576);
    assert_eq!(
        state.progress_line(at(640)).as_deref(),
        Some("[film] 75% - chunk 3/4 - 0.3 fps - 4.0 MB - 5m20s left")
    );
    assert_eq!(state.progress_line(at(939)), None);

    state.step(Step::Audio, at(940));
    assert_eq!(state.progress_line(at(2000)), None, "the encode is over");
}

#[test]
fn frames_of_a_running_chunk_count_but_those_of_a_probe_do_not() {
    let start = Instant::now();
    let mut state = encoding(start);
    worker_starts(&mut state, 0, true, 50);
    worker_starts(&mut state, 1, false, 80);
    let job = state.job_view(start + Duration::from_secs(10)).unwrap();
    assert_eq!((job.chunks_done, job.chunks), (1, 4));
    assert_eq!((job.frames_done, job.frames), (150, 400));
    assert_eq!(job.bytes, 1300);
    assert_eq!(job.fps, 5.0);
    assert_eq!(job.left_secs, Some(50));
    assert_eq!(job.workers.len(), 2);
    assert_eq!((job.workers[0].chunk, job.workers[0].frames_done), (2, 50));
    assert_eq!(job.workers[1].frames_done, 80);

    state.chunk_done(Some(0), 100, 700);
    let job = state.job_view(start + Duration::from_secs(10)).unwrap();
    assert_eq!(
        (job.chunks_done, job.frames_done, job.bytes),
        (2, 200, 1700)
    );
    assert_eq!(job.workers[0], WorkerView::default());
}

#[test]
fn a_file_read_for_an_earlier_encode_does_not_count_for_the_next_one() {
    let mut state = encoding(Instant::now());
    worker_starts(&mut state, 0, true, 50);
    state.worker(Some(0)).unwrap().file = Some((7, "/tmp/next.ivf".into()));
    state.encoder_wrote(0, 0, 99, 999);
    assert_eq!(state.worker(Some(0)).unwrap().view.frames_done, 50);
    assert_eq!(
        state.encoder_files(),
        [(0, 7, PathBuf::from("/tmp/next.ivf"))]
    );
}

#[test]
fn nothing_is_shown_as_left_before_the_first_frame_and_the_rate_stops_with_the_encode() {
    let start = Instant::now();
    let mut state = encoding(start);
    let job = state.job_view(start + Duration::from_secs(10)).unwrap();
    assert_eq!((job.fps, job.left_secs), (0.0, None));

    state.chunk_done(None, 300, 0);
    state.step(Step::Audio, start + Duration::from_secs(100));
    let job = state.job_view(start + Duration::from_secs(5000)).unwrap();
    assert_eq!((job.fps, job.left_secs), (3.0, None));
    assert_eq!(job.step, 2);
    assert!(job.workers.is_empty());
}

#[test]
fn a_started_job_leaves_the_queue_and_a_rescan_adds_new_files_behind_it() {
    let now = Instant::now();
    let mut state = state();
    state.queue = vec![
        entry("/in/p/a.mkv"),
        entry("/in/p/c.mkv"),
        entry("/in/q/b.mkv"),
    ];
    state.begin(Path::new("/in/p/a.mkv"), "a", 1);
    assert_eq!(names(&state), ["c.mkv", "b.mkv"]);

    let scanned = ["/in/p/a.mkv", "/in/p/aa.mkv", "/in/p/c.mkv", "/in/q/b.mkv"];
    state.requeue(scanned.map(entry).to_vec(), now);
    assert_eq!(names(&state), ["c.mkv", "b.mkv", "aa.mkv"]);
    assert_eq!(state.scanned, Some(now));

    state.requeue(vec![entry("/in/p/aa.mkv")], now);
    assert_eq!(names(&state), ["aa.mkv"]);
}

#[test]
fn the_snapshot_lists_the_head_of_a_long_queue_and_counts_all_of_it() {
    let mut state = state();
    state.queue = (0..QUEUE_SHOWN + 30)
        .map(|n| entry(&format!("/in/p/{n}.mkv")))
        .collect();
    let snapshot = state.snapshot(Instant::now());
    assert_eq!(snapshot.queue.len(), QUEUE_SHOWN);
    assert_eq!(snapshot.queued, QUEUE_SHOWN + 30);
}

#[test]
fn a_file_that_fails_again_keeps_one_line_and_old_results_make_room() {
    let mut state = state();
    let fail = |state: &mut State, reason: &str| {
        state.finish(|name| Finished {
            name,
            failed: Some(reason.into()),
            ..Finished::default()
        })
    };
    fail(&mut state, "no job is running");
    assert!(state.done.is_empty());

    state.begin(Path::new("/in/p/a.mkv"), "a", 1);
    fail(&mut state, "first");
    state.begin(Path::new("/in/p/b.mkv"), "b", 1);
    fail(&mut state, "other");
    state.begin(Path::new("/in/p/a.mkv"), "a", 1);
    fail(&mut state, "second");
    let done = state.snapshot(Instant::now()).done;
    assert_eq!(done.len(), 2);
    assert_eq!(
        (done[1].name.as_str(), done[1].failed.as_deref()),
        ("a.mkv", Some("second"))
    );

    for n in 0..DONE_KEPT + 5 {
        state.begin(Path::new(&format!("/in/p/{n}.mkv")), "n", 1);
        fail(&mut state, "again");
    }
    let done = state.snapshot(Instant::now()).done;
    assert_eq!(done.len(), DONE_KEPT);
    assert_eq!(done[DONE_KEPT - 1].name, format!("{}.mkv", DONE_KEPT + 4));
}

#[test]
fn a_warning_is_shown_without_the_name_of_its_job_and_only_while_one_runs() {
    let mut state = state();
    state.warning("skipping /input/film.mkv: a video goes into a folder with an encode.toml");
    state.begin(
        Path::new("/in/p/[Group] Show - 01.mkv"),
        "[Group] Show - 01",
        1,
    );
    assert_eq!(state.job_view(Instant::now()).unwrap().warning, "");
    state.warning("[[Group] Show - 01] HDR metadata incomplete - missing: MaxCLL");
    assert_eq!(
        state.job_view(Instant::now()).unwrap().warning,
        "HDR metadata incomplete - missing: MaxCLL"
    );
    state.warning("FFVship did not say how it read the files - its scores go unchecked");
    assert_eq!(
        state.job_view(Instant::now()).unwrap().warning,
        "FFVship did not say how it read the files - its scores go unchecked"
    );
}

#[test]
fn a_copy_job_has_no_encode_step() {
    let mut state = state();
    state.begin(Path::new("/in/p/a.mkv"), "a", 1);
    let job = state.job.as_mut().unwrap();
    job.view.steps.retain(|s| s != Step::Encode.name());
    state.step(Step::Encode, Instant::now());
    assert_eq!(state.job_view(Instant::now()).unwrap().step, 0);
    state.step(Step::Mux, Instant::now());
    let view = state.job_view(Instant::now()).unwrap();
    assert_eq!(view.steps[view.step], "mux");
    assert_eq!(view.step, 2);
}

#[test]
fn the_preparation_names_what_runs_from_the_start_until_the_encode() {
    let mut state = state();
    let shown = |state: &State| state.job_view(Instant::now()).unwrap().activity;
    assert_eq!(state.activity("indexing"), "");
    state.begin(Path::new("/in/p/a.mkv"), "a", 1);
    assert_eq!(shown(&state), "starting");
    assert_eq!(state.activity("reading the source"), "starting");
    let before = state.activity("indexing");
    assert_eq!(shown(&state), "indexing");
    state.activity(&before);
    assert_eq!(shown(&state), "reading the source");
    state.encoding(4, 400, resumed(0, 0, 0), 2, Instant::now());
    assert_eq!(shown(&state), "");
}
