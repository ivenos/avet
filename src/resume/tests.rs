use super::*;

fn scenes(n: usize) -> Vec<SceneEntry> {
    (0..n)
        .map(|i| SceneEntry {
            index: i,
            start_frame: i as u64 * 10,
            end_frame: i as u64 * 10 + 9,
        })
        .collect()
}

#[test]
fn a_chunk_is_done_only_with_the_frames_and_the_size_it_was_finished_with() {
    let dir = tempfile::TempDir::new().unwrap();
    let chunk = dir.path().join("00001.ivf");
    std::fs::write(&chunk, b"encoded").unwrap();
    let done = DoneFile::load_or_create(&dir.path().join("done.json")).unwrap();
    assert!(!done.is_done("00001", &chunk, 24));

    done.mark_done("00001", 24, 7).unwrap();
    assert!(done.is_done("00001", &chunk, 24));
    assert!(!done.is_done("00001", &chunk, 25));
    std::fs::write(&chunk, b"cut").unwrap();
    assert!(!done.is_done("00001", &chunk, 24));
}

#[test]
fn a_shorter_rewrite_leaves_no_tail_and_no_temp_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("scenes.json");

    write_scenes(&path, &scenes(50)).unwrap();
    assert_eq!(read_scenes(&path).unwrap().len(), 50);

    write_scenes(&path, &scenes(1)).unwrap();
    let back = read_scenes(&path).unwrap();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].end_frame, 9);

    assert!(
        !path.with_extension("json.tmp").exists(),
        "scratch file left behind"
    );
}

#[test]
fn a_source_replaced_under_the_same_name_discards_the_temp_dir() {
    let dir = tempfile::TempDir::new().unwrap();
    let source = dir.path().join("Film.mkv");
    std::fs::write(&source, b"first video").unwrap();

    let temp = TempDir::for_video(dir.path(), "Film");
    temp.claim_source(&source, "Film").unwrap();
    let chunk = temp.chunk_path("00001");
    std::fs::write(&chunk, b"chunk of the first video").unwrap();

    temp.claim_source(&source, "Film").unwrap();
    assert!(chunk.exists(), "the same file must keep its chunks");

    std::fs::write(&source, b"a different video of another length").unwrap();
    temp.claim_source(&source, "Film").unwrap();
    assert!(
        !chunk.exists(),
        "chunks of the old video survived the replacement"
    );
    assert_eq!(temp.recorded_id(), Some(source_id(&source).unwrap()));
}

#[test]
fn a_source_that_cannot_be_read_keeps_the_temp_dir() {
    let dir = tempfile::TempDir::new().unwrap();
    let source = dir.path().join("Film.mkv");
    std::fs::write(&source, b"video").unwrap();

    let temp = TempDir::for_video(dir.path(), "Film");
    temp.claim_source(&source, "Film").unwrap();
    let chunk = temp.chunk_path("00001");
    std::fs::write(&chunk, b"chunk").unwrap();

    // A share that drops out reads as no file at all, which is no replacement.
    std::fs::remove_file(&source).unwrap();
    assert!(temp.claim_source(&source, "Film").is_err());
    assert!(chunk.exists());
    assert!(!temp.source_unchanged(&source));
}

#[test]
fn an_empty_source_record_keeps_the_chunks() {
    let dir = tempfile::TempDir::new().unwrap();
    let source = dir.path().join("Film.mkv");
    std::fs::write(&source, b"video").unwrap();

    let temp = TempDir::for_video(dir.path(), "Film");
    temp.claim_source(&source, "Film").unwrap();
    let chunk = temp.chunk_path("00001");
    std::fs::write(&chunk, b"chunk").unwrap();
    std::fs::write(&temp.source_id_path, b"").unwrap();

    temp.claim_source(&source, "Film").unwrap();
    assert!(chunk.exists());
    assert_eq!(temp.recorded_id(), Some(source_id(&source).unwrap()));
}

#[test]
fn a_cut_off_discard_keeps_the_record_of_the_old_source() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().unwrap();
    let source = dir.path().join("Film.mkv");
    std::fs::write(&source, b"video").unwrap();
    let temp = TempDir::for_video(dir.path(), "Film");
    temp.claim_source(&source, "Film").unwrap();
    let recorded = temp.recorded_id();
    let stuck = temp.path.join("stuck");
    std::fs::create_dir(&stuck).unwrap();
    std::fs::write(stuck.join("file"), b"").unwrap();
    let mode = |m| std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);

    std::fs::write(&source, b"a different video").unwrap();
    assert!(temp.claim_source(&source, "Film").is_err());
    mode(0o755);
    assert_eq!(temp.recorded_id(), recorded);
}

#[test]
fn a_delivered_job_leaves_only_what_finishes_the_archiving() {
    let dir = tempfile::TempDir::new().unwrap();
    let source = dir.path().join("Film.mkv");
    std::fs::write(&source, b"video").unwrap();

    let temp = TempDir::for_video(dir.path(), "Film");
    temp.claim_source(&source, "Film").unwrap();
    std::fs::write(temp.chunk_path("00001"), b"chunk").unwrap();
    std::fs::write(&temp.index_path, b"index").unwrap();
    assert!(!temp.awaits_archiving(&source));

    temp.mark_delivered(false).unwrap();
    assert!(temp.chunk_path("00001").exists() && temp.awaits_archiving(&source));
    temp.clear_work().unwrap();
    let mut left: Vec<_> = std::fs::read_dir(&temp.path)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["delivered", "source.path"]);
    assert!(temp.awaits_archiving(&source));
    std::fs::write(&source, b"a different video").unwrap();
    assert!(!temp.awaits_archiving(&source));

    temp.finish_delivery().unwrap();
    assert!(!temp.path.exists());

    temp.claim_source(&source, "Film").unwrap();
    std::fs::write(temp.chunk_path("00001"), b"chunk").unwrap();
    temp.mark_delivered(true).unwrap();
    assert!(temp.chunk_path("00001").exists() && temp.awaits_archiving(&source));
    temp.finish_delivery().unwrap();
    assert!(temp.chunk_path("00001").exists() && !temp.delivered_path.exists());
}

fn claimed_with_chunk(dir: &Path, bytes: &[u8]) -> (PathBuf, TempDir, PathBuf) {
    let source = dir.join("Film.mkv");
    std::fs::write(&source, bytes).unwrap();
    let temp = TempDir::for_video(dir, "Film");
    temp.claim_source(&source, "Film").unwrap();
    let chunk = temp.chunk_path("00001");
    std::fs::write(&chunk, b"chunk").unwrap();
    (source, temp, chunk)
}

#[test]
fn only_other_bytes_at_either_end_discard_the_chunks_of_a_source_of_the_same_size() {
    let size = 3usize << 20;
    for at in [0, (1 << 20) - 1, size - (1 << 20), size - 1] {
        let dir = tempfile::TempDir::new().unwrap();
        let first = vec![7u8; size];
        let (source, temp, chunk) = claimed_with_chunk(dir.path(), &first);

        let touched = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(touched)
            .unwrap();
        temp.claim_source(&source, "Film").unwrap();
        assert!(chunk.exists(), "a touch discarded the chunks");

        let copy = dir.path().join("copy");
        std::fs::write(&copy, &first).unwrap();
        std::fs::rename(&copy, &source).unwrap();
        temp.claim_source(&source, "Film").unwrap();
        assert!(
            chunk.exists() && temp.source_unchanged(&source),
            "an identical copy discarded the chunks"
        );

        let mut other = first;
        other[at] = 8;
        std::fs::write(&source, &other).unwrap();
        assert!(!temp.source_unchanged(&source), "byte {at} went unnoticed");
        temp.claim_source(&source, "Film").unwrap();
        assert!(
            !chunk.exists(),
            "chunks of the old video survived a change at byte {at}"
        );
    }
}

#[test]
fn a_small_source_is_compared_in_full() {
    for size in [5usize, (1 << 20) + 5, 2 << 20] {
        let dir = tempfile::TempDir::new().unwrap();
        let first = vec![7u8; size];
        let (source, temp, _chunk) = claimed_with_chunk(dir.path(), &first);
        let mut other = first;
        other[size - 1] = 8;
        std::fs::write(&source, &other).unwrap();
        assert!(
            !temp.source_unchanged(&source),
            "a change in a file of {size} bytes went unnoticed"
        );
    }
}

#[test]
fn a_scan_reads_a_failed_source_again_only_after_its_size_or_mtime_moved() {
    let dir = tempfile::TempDir::new().unwrap();
    let (source, temp, _) = claimed_with_chunk(dir.path(), b"video");
    let then = std::fs::metadata(&source).unwrap().modified().unwrap();
    assert!(!temp.source_replaced(&source));

    std::fs::write(&source, b"other").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(then)
        .unwrap();
    assert!(
        !temp.source_replaced(&source),
        "the unchanged size and mtime were read again"
    );

    let later = then + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert!(temp.source_replaced(&source));
}

#[test]
fn a_record_without_a_hash_keeps_the_chunks_and_is_rewritten() {
    let dir = tempfile::TempDir::new().unwrap();
    let (source, temp, chunk) = claimed_with_chunk(dir.path(), b"video");
    let two_lines = format!("{}\n5", source.display());
    std::fs::write(&temp.source_id_path, &two_lines).unwrap();

    assert!(temp.source_unchanged(&source));
    assert_eq!(temp.recorded_id(), Some(source_id(&source).unwrap()));
    temp.claim_source(&source, "Film").unwrap();
    assert!(chunk.exists(), "a job in flight lost its chunks");
    let rewritten = std::fs::read_to_string(&temp.source_id_path).unwrap();
    assert_ne!(rewritten, two_lines);
    assert_eq!(rewritten, source_id(&source).unwrap());

    std::fs::write(&temp.source_id_path, &two_lines).unwrap();
    temp.mark_delivered(false).unwrap();
    assert!(temp.awaits_archiving(&source));
    assert_eq!(
        std::fs::read_to_string(&temp.source_id_path).unwrap(),
        source_id(&source).unwrap()
    );
    std::fs::remove_file(&temp.delivered_path).unwrap();

    std::fs::write(&temp.source_id_path, &two_lines).unwrap();
    std::fs::write(&source, b"longer video").unwrap();
    assert!(!temp.source_unchanged(&source));
    temp.claim_source(&source, "Film").unwrap();
    assert!(!chunk.exists(), "a record of another size kept the chunks");
}

#[test]
fn a_failed_marker_with_a_record_without_a_hash_still_blocks_its_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let (input, output) = (dir.path().join("input"), dir.path().join("output"));
    let profile = input.join("p");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    let source = profile.join("film.mkv");
    std::fs::write(&source, b"video").unwrap();

    let temp = TempDir::for_video(&output, "film");
    temp.create_dirs().unwrap();
    std::fs::write(&temp.failed_path, b"boom").unwrap();
    std::fs::write(&temp.source_id_path, format!("{}\n5", source.display())).unwrap();
    assert_ne!(
        source_id(&source).unwrap(),
        format!("{}\n5", source.display())
    );
    assert_eq!(crate::scanner::scan(&input, &output).unwrap().len(), 0);

    std::fs::write(&source, b"other").unwrap();
    std::fs::write(&temp.source_id_path, source_id(&source).unwrap()).unwrap();
    std::fs::write(&source, b"third").unwrap();
    assert_eq!(
        crate::scanner::scan(&input, &output).unwrap().len(),
        1,
        "a marker outlived its file"
    );
}

#[test]
fn a_source_that_turned_unreadable_is_the_same_file_but_not_archived() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().unwrap();
    let (source, temp, chunk) = claimed_with_chunk(dir.path(), b"video");
    temp.mark_delivered(false).unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&source).is_ok() {
        return; // running as root, where nothing is unreadable
    }

    let hashed = temp.record();
    assert!(temp.source_unchanged(&source));
    assert!(!temp.awaits_archiving(&source));
    temp.claim_source(&source, "Film").unwrap();
    assert!(chunk.exists());
    assert_eq!(
        temp.record(),
        hashed,
        "a failed read cost the record its hash"
    );
}

#[test]
fn a_source_unreadable_from_the_start_is_recorded_and_a_new_file_lifts_its_marker() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().unwrap();
    let (input, output) = (dir.path().join("input"), dir.path().join("output"));
    let profile = input.join("p");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    let source = profile.join("film.mkv");
    std::fs::write(&source, b"video").unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&source).is_ok() {
        return; // running as root, where nothing is unreadable
    }

    let temp = TempDir::for_video(&output, "film");
    temp.claim_source(&source, "film").unwrap();
    assert_eq!(temp.record(), Some(format!("{}\n5", source.display())));
    std::fs::write(&temp.failed_path, b"Permission denied").unwrap();
    assert_eq!(crate::scanner::scan(&input, &output).unwrap().len(), 0);

    std::fs::remove_file(&source).unwrap();
    std::fs::write(&source, b"another video").unwrap();
    assert_eq!(
        crate::scanner::scan(&input, &output).unwrap().len(),
        1,
        "the new file stayed locked out"
    );
}

#[test]
fn a_second_write_replaces_a_symlink_at_the_scratch_name_and_spares_its_target() {
    let dir = tempfile::TempDir::new().unwrap();
    let precious = dir.path().join("precious.txt");
    std::fs::write(&precious, b"only copy").unwrap();
    let state = dir.path().join("source.path");
    std::os::unix::fs::symlink(&precious, dir.path().join("source.path.tmp")).unwrap();

    write_atomic(&state, b"new").unwrap();
    assert_eq!(std::fs::read(&precious).unwrap(), b"only copy");
    assert_eq!(std::fs::read(&state).unwrap(), b"new");
    assert!(!dir.path().join("source.path.tmp").is_symlink());
}

#[test]
fn claiming_a_temp_dir_removes_the_links_in_it_and_spares_their_targets() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::TempDir::new().unwrap();
    let (source, temp, chunk) = claimed_with_chunk(dir.path(), b"video");
    let precious = dir.path().join("precious.txt");
    std::fs::write(&precious, b"only copy").unwrap();
    let recorded = temp.record();

    symlink(&precious, &temp.mux_path).unwrap();
    symlink(&precious, temp.chunk_path("00002")).unwrap();
    symlink(dir.path().join("nothing"), &temp.video_path).unwrap();
    temp.claim_source(&source, "Film").unwrap();

    assert!(!temp.mux_path.is_symlink() && !temp.video_path.is_symlink());
    assert!(!temp.chunk_path("00002").is_symlink());
    assert_eq!(std::fs::read(&precious).unwrap(), b"only copy");
    assert!(chunk.exists(), "a real chunk went with the links");
    assert_eq!(temp.record(), recorded);
}

#[test]
fn removing_unfinished_chunks_spares_the_folder_a_link_at_chunks_points_to() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::TempDir::new().unwrap();
    let library = dir.path().join("Library");
    std::fs::create_dir(&library).unwrap();
    std::fs::write(library.join("film.mkv"), b"kept").unwrap();
    let temp = TempDir::for_video(dir.path(), "Film");
    std::fs::create_dir(&temp.path).unwrap();
    symlink(&library, &temp.chunks_dir).unwrap();

    temp.remove_unfinished_chunks();

    assert_eq!(std::fs::read(library.join("film.mkv")).unwrap(), b"kept");
}

#[test]
fn a_link_at_chunks_or_at_the_source_record_is_replaced_by_the_real_thing() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::TempDir::new().unwrap();
    let source = dir.path().join("Film.mkv");
    std::fs::write(&source, b"video").unwrap();
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("keep.ivf"), b"kept").unwrap();
    let record = dir.path().join("record");
    std::fs::write(&record, source_id(&source).unwrap()).unwrap();

    let temp = TempDir::for_video(dir.path(), "Film");
    std::fs::create_dir(&temp.path).unwrap();
    symlink(&elsewhere, &temp.chunks_dir).unwrap();
    symlink(&record, &temp.source_id_path).unwrap();
    temp.claim_source(&source, "Film").unwrap();

    assert!(temp.chunks_dir.is_dir() && !temp.chunks_dir.is_symlink());
    assert!(!temp.source_id_path.is_symlink());
    assert_eq!(temp.record(), Some(source_id(&source).unwrap()));
    assert_eq!(std::fs::read(elsewhere.join("keep.ivf")).unwrap(), b"kept");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 1);

    let chunk = temp.chunk_path("00001");
    std::fs::write(&chunk, b"chunk").unwrap();
    std::fs::write(&record, "/input/Other.mkv\n7").unwrap();
    std::fs::remove_file(&temp.source_id_path).unwrap();
    symlink(&record, &temp.source_id_path).unwrap();
    temp.claim_source(&source, "Film").unwrap();

    assert!(!chunk.exists(), "a link naming another video kept its work");
    assert_eq!(temp.record(), Some(source_id(&source).unwrap()));
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        "/input/Other.mkv\n7"
    );
}

#[test]
fn a_temp_dir_that_is_a_symlink_is_replaced_and_its_target_spared() {
    let dir = tempfile::TempDir::new().unwrap();
    let finished = dir.path().join("Finished");
    std::fs::create_dir_all(finished.join("Season 1")).unwrap();
    std::fs::write(finished.join("movie.mkv"), b"finished").unwrap();
    std::fs::write(finished.join("Season 1/episode.mkv"), b"finished").unwrap();
    let source = dir.path().join("Film.mkv");
    std::fs::write(&source, b"video").unwrap();
    std::os::unix::fs::symlink(&finished, dir.path().join(".avet_Film")).unwrap();

    let temp = TempDir::for_video(dir.path(), "Film");
    assert!(!temp.path.is_symlink());
    temp.claim_source(&source, "Film").unwrap();
    assert!(temp.path.is_dir() && !temp.path.is_symlink());
    std::fs::write(temp.chunk_path("00001"), b"chunk").unwrap();
    temp.mark_delivered(false).unwrap();
    temp.clear_work().unwrap();
    temp.finish_delivery().unwrap();

    assert_eq!(
        std::fs::read(finished.join("movie.mkv")).unwrap(),
        b"finished"
    );
    assert_eq!(
        std::fs::read(finished.join("Season 1/episode.mkv")).unwrap(),
        b"finished"
    );
    assert_eq!(std::fs::read_dir(&finished).unwrap().count(), 2);
}

#[test]
fn a_symlink_that_cannot_be_removed_is_never_written_or_cleared_through() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().unwrap();
    let finished = dir.path().join("Finished");
    std::fs::create_dir_all(&finished).unwrap();
    std::fs::write(finished.join("movie.mkv"), b"finished").unwrap();
    std::fs::write(finished.join("delivered"), b"keep").unwrap();
    let output = dir.path().join("output");
    std::fs::create_dir_all(&output).unwrap();
    let source = dir.path().join("Film.mkv");
    std::fs::write(&source, b"video").unwrap();
    std::fs::write(finished.join("source.path"), source_id(&source).unwrap()).unwrap();
    std::os::unix::fs::symlink(&finished, output.join(".avet_Film")).unwrap();
    std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o555)).unwrap();

    let temp = TempDir::for_video(&output, "Film");
    let held = temp.path.is_symlink();
    let refused = held
        && temp.create_dirs().is_err()
        && temp.claim_source(&source, "Film").is_err()
        && temp.clear_work().is_err()
        && temp.finish_delivery().is_err()
        && !temp.awaits_archiving(&source);
    std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !held {
        return; // running as root, where the folder's mode stops nobody
    }

    assert!(refused);
    assert!(!finished.join("chunks").exists());
    assert_eq!(
        std::fs::read(finished.join("movie.mkv")).unwrap(),
        b"finished"
    );
    assert_eq!(std::fs::read(finished.join("delivered")).unwrap(), b"keep");
}

#[test]
fn a_long_name_still_gets_a_temp_dir_of_its_own() {
    assert_eq!(temp_dir_name("Film"), ".avet_Film");
    let long = "ü".repeat(125) + "x";
    let a = temp_dir_name(&long);
    let b = temp_dir_name(&("ü".repeat(125) + "y"));
    assert!(
        a.len() <= 255 && b.len() <= 255,
        "{} and {} bytes",
        a.len(),
        b.len()
    );
    assert_ne!(a, b);
    assert_eq!(a, temp_dir_name(&long));

    let dir = tempfile::TempDir::new().unwrap();
    TempDir::for_video(dir.path(), &long).create_dirs().unwrap();
}

#[test]
fn a_solved_crf_survives_into_the_next_run() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("tq.json");

    let cache = CrfCache::load_or_create(&path).unwrap();
    assert_eq!(cache.get("00001"), None);
    cache.insert("00001", 28.25, 9.512).unwrap();
    cache.insert("00002", 31.0, f64::NAN).unwrap();

    // Each chunk costs several probe encodes and measurements to solve again.
    let reloaded = CrfCache::load_or_create(&path).unwrap();
    assert_eq!(reloaded.get("00001"), Some(28.25));
    assert_eq!(reloaded.jod("00001"), Some(9.512));
    assert_eq!(
        (reloaded.get("00002"), reloaded.jod("00002")),
        (Some(31.0), None)
    );
    assert_eq!(reloaded.get("00003"), None);

    assert!(reloaded.unmeasured("00001"));
    assert!(!reloaded.unmeasured("00002") && !reloaded.unmeasured("00003"));
    reloaded.set_measured("00001", 9.47).unwrap();
    reloaded.set_measured("00002", 9.5).unwrap();
    let again = CrfCache::load_or_create(&path).unwrap();
    assert!(!again.unmeasured("00001"));
    assert_eq!(
        (
            again.get("00001"),
            again.jod("00001"),
            again.probed("00001")
        ),
        (Some(28.25), Some(9.47), Some(9.512))
    );
    assert_eq!((again.get("00002"), again.jod("00002")), (Some(31.0), None));
}

#[test]
fn a_tq_json_of_bare_crfs_still_resumes() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("tq.json");
    std::fs::write(&path, r#"{"00001": 28.25, "00002": 31.0}"#).unwrap();

    let cache = CrfCache::load_or_create(&path).unwrap();
    assert_eq!(
        (cache.get("00001"), cache.jod("00001")),
        (Some(28.25), None)
    );
    cache.insert("00003", 33.5, 9.6).unwrap();
    let reloaded = CrfCache::load_or_create(&path).unwrap();
    assert_eq!(
        (
            reloaded.get("00002"),
            reloaded.get("00003"),
            reloaded.jod("00003")
        ),
        (Some(31.0), Some(33.5), Some(9.6))
    );
}

#[test]
fn a_missing_or_empty_state_file_reads_as_the_default() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("done.json");

    let done: DoneState = load_json_or_default(&path, "done.json").unwrap();
    assert!(done.chunks.is_empty());

    // What a crash between create and flush leaves behind.
    std::fs::write(&path, b"").unwrap();
    let done: DoneState = load_json_or_default(&path, "done.json").unwrap();
    assert!(done.chunks.is_empty());
}

#[test]
fn a_damaged_done_json_or_tq_json_starts_its_list_over() {
    let dir = tempfile::TempDir::new().unwrap();
    let done_path = dir.path().join("done.json");
    std::fs::write(
        &done_path,
        br#"{"chunks": {"00001": {"frames": 48, "size_by"#,
    )
    .unwrap();
    let done = DoneFile::load_or_create(&done_path).unwrap();
    assert!(done.state.lock().unwrap().chunks.is_empty());
    done.mark_done("00001", 48, 1000).unwrap();
    let reloaded = DoneFile::load_or_create(&done_path).unwrap();
    assert_eq!(reloaded.state.lock().unwrap().chunks["00001"].frames, 48);

    let tq_path = dir.path().join("tq.json");
    std::fs::write(&tq_path, b"\0\0garbage").unwrap();
    let tq = CrfCache::load_or_create(&tq_path).unwrap();
    assert_eq!(tq.get("00001"), None);
    tq.insert("00001", 28.25, 9.5).unwrap();
    assert_eq!(
        CrfCache::load_or_create(&tq_path).unwrap().get("00001"),
        Some(28.25)
    );
}

struct Orphans {
    _root: tempfile::TempDir,
    input: PathBuf,
    output: PathBuf,
}

impl Orphans {
    fn new() -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let (input, output) = (root.path().join("input"), root.path().join("output"));
        std::fs::create_dir_all(input.join("movies/Film")).unwrap();
        std::fs::write(input.join("movies/encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        std::fs::create_dir_all(output.join("Film")).unwrap();
        Orphans {
            _root: root,
            input,
            output,
        }
    }

    fn job(&self, source: &Path) -> PathBuf {
        let rel = source.strip_prefix(&self.input).unwrap().parent().unwrap();
        let out = self
            .output
            .join(rel.components().skip(1).collect::<PathBuf>());
        let temp = TempDir::for_video(&out, source.file_stem().unwrap().to_str().unwrap());
        temp.create_dirs().unwrap();
        std::fs::write(
            &temp.source_id_path,
            format!("{}\n1234\n{HASH_PREFIX}0123456789abcdef", source.display()),
        )
        .unwrap();
        temp.path
    }
}

#[test]
fn the_job_folder_of_a_source_gone_from_its_profile_is_removed() {
    let o = Orphans::new();
    let gone = o.job(&o.input.join("movies/Film/Film.mkv"));
    let kept_file = o.input.join("movies/Other.mkv");
    std::fs::write(&kept_file, b"video").unwrap();
    let kept = o.job(&kept_file);
    remove_orphans(&o.input, &o.output);
    assert!(!gone.exists());
    assert!(kept.exists());
}

#[test]
fn a_job_folder_stays_while_its_profile_folder_is_gone() {
    let o = Orphans::new();
    let job = o.job(&o.input.join("unmounted/Film.mkv"));
    remove_orphans(&o.input, &o.output);
    assert!(job.exists());
}

#[test]
fn a_job_folder_stays_while_its_profile_folder_is_an_empty_mount_point() {
    let o = Orphans::new();
    std::fs::create_dir_all(o.input.join("share")).unwrap();
    let job = o.job(&o.input.join("share/Film.mkv"));
    remove_orphans(&o.input, &o.output);
    assert!(job.exists());
}

#[test]
fn a_job_folder_stays_while_its_source_cannot_be_looked_up() {
    use std::os::unix::fs::PermissionsExt;

    let o = Orphans::new();
    let source = o.input.join("movies/Film/Film.mkv");
    std::fs::write(&source, b"video").unwrap();
    let job = o.job(&source);
    let folder = o.input.join("movies/Film");
    let mode = |mode| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode));
    mode(0o000).unwrap();
    if source.symlink_metadata().is_ok() {
        return mode(0o755).unwrap(); // running as root, where every folder can be searched
    }
    remove_orphans(&o.input, &o.output);
    mode(0o755).unwrap();
    assert!(job.exists());
}

#[test]
fn a_job_folder_stays_next_to_a_finished_output() {
    let o = Orphans::new();
    let job = o.job(&o.input.join("movies/Film/Film.mkv"));
    std::fs::write(o.output.join("Film/Film.mkv"), b"encoded").unwrap();
    remove_orphans(&o.input, &o.output);
    assert!(job.exists());
}

#[test]
fn a_job_folder_of_another_input_folder_stays() {
    let o = Orphans::new();
    let job = o.job(&o.input.join("movies/Film/Film.mkv"));
    std::fs::write(
        job.join("source.path"),
        format!("/elsewhere/movies/Film/Film.mkv\n1234\n{HASH_PREFIX}0123456789abcdef"),
    )
    .unwrap();
    remove_orphans(&o.input, &o.output);
    assert!(job.exists());
}

#[test]
fn a_job_folder_without_a_record_stays() {
    let o = Orphans::new();
    let job = o.job(&o.input.join("movies/Film/Film.mkv"));
    std::fs::remove_file(job.join("source.path")).unwrap();
    remove_orphans(&o.input, &o.output);
    assert!(job.exists());
}

#[test]
fn hidden_folders_in_the_output_are_not_searched() {
    let o = Orphans::new();
    let hidden = o.output.join(".trickplay");
    std::fs::create_dir_all(&hidden).unwrap();
    let job = o.job(&o.input.join("movies/Film/Film.mkv"));
    let inside = hidden.join(job.file_name().unwrap());
    std::fs::rename(&job, &inside).unwrap();
    remove_orphans(&o.input, &o.output);
    assert!(inside.exists());
}
