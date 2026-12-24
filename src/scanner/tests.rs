use super::*;
use std::fs;
use tempfile::TempDir;

fn make_dirs() -> (TempDir, PathBuf, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let input = tmp.path().join("input");
    let output = tmp.path().join("output");
    fs::create_dir_all(&input).unwrap();
    fs::create_dir_all(&output).unwrap();
    (tmp, input, output)
}

#[test]
fn a_profile_whose_encode_toml_is_a_fifo_is_skipped() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(profile.join("encode.toml"))
        .status()
        .unwrap();
    assert!(status.success());
    fs::write(profile.join("film.mkv"), b"fake").unwrap();

    assert!(scan(&input, &output).unwrap().is_empty());
}

#[test]
fn scan_finds_profile_with_video() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("test-profile");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();

    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].source_file.file_name().unwrap(), "film.mkv");
}

#[test]
fn a_profile_with_a_leading_dot_is_scanned_and_a_dot_folder_inside_a_profile_is_not() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join(".anime");
    fs::create_dir_all(profile.join(".hidden")).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();
    fs::write(profile.join(".hidden").join("other.mkv"), b"fake").unwrap();

    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].source_file, profile.join("film.mkv"));
}

#[test]
fn names_with_a_line_break_are_picked_up() {
    let (_tmp, input, output) = make_dirs();
    let folder = input.join("p").join("Show\nPart 2");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        input.join("p").join("encode.toml"),
        b"encoder = \"svt-av1\"\n",
    )
    .unwrap();
    fs::write(folder.join("film\r\n.mkv"), b"fake").unwrap();

    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].stem(), "film\r\n");
    assert_eq!(jobs[0].rel_dir, PathBuf::from("Show\nPart 2"));
}

#[test]
fn scan_skips_processed_dir() {
    let (_tmp, input, output) = make_dirs();
    let processed = input.join("processed");
    fs::create_dir_all(&processed).unwrap();
    fs::write(processed.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(processed.join("film.mkv"), b"fake").unwrap();

    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 0);
}

#[test]
fn scan_skips_existing_output() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();
    fs::write(output.join("film.mkv"), b"done").unwrap();

    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 0);
}

#[test]
fn a_source_left_behind_by_a_stop_after_its_output_is_queued_for_archiving() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    let source = profile.join("film.mkv");
    fs::write(&source, b"fake").unwrap();
    fs::write(output.join("film.mkv"), b"done").unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 0);

    let temp = crate::resume::TempDir::for_video(&output, "film");
    temp.claim_source(&source, "film").unwrap();
    temp.mark_delivered(false).unwrap();
    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].delivered);

    fs::write(&source, b"another video").unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 0);
}

#[test]
fn an_empty_output_file_is_a_leftover_not_a_finished_encode() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();
    fs::write(output.join("film.mkv"), b"").unwrap();

    assert_eq!(scan(&input, &output).unwrap().len(), 1);
}

#[test]
fn an_empty_source_and_one_whose_output_name_is_too_long_are_not_jobs() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("copying.mkv"), b"").unwrap();
    fs::write(profile.join(format!("{}.ts", "a".repeat(252))), b"fake").unwrap();
    fs::write(profile.join(format!("{}.ts", "b".repeat(251))), b"fake").unwrap();

    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].stem(), "b".repeat(251));
}

#[test]
fn scan_skips_dir_without_toml() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("no-toml");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();

    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 0);
}

#[test]
fn scan_drops_files_that_share_a_stem() {
    let (_tmp, input, output) = make_dirs();
    for p in ["a", "b"] {
        let profile = input.join(p);
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();
    }
    assert_eq!(scan(&input, &output).unwrap().len(), 0);
}

#[test]
fn a_folder_holds_videos_only_through_visible_video_files() {
    let (_tmp, input, _output) = make_dirs();
    let show = input.join("Show");
    fs::create_dir_all(show.join("Season 1")).unwrap();
    fs::write(show.join("Season 1").join("notes.txt"), b"").unwrap();
    assert!(!holds_video(&show));
    fs::create_dir_all(show.join(".trash")).unwrap();
    fs::write(show.join(".trash").join("old.mkv"), b"x").unwrap();
    assert!(!holds_video(&show));
    fs::write(show.join("Season 1").join("Episode 01.MKV"), b"x").unwrap();
    assert!(holds_video(&show));
}

#[test]
fn scan_drops_same_stem_with_different_extensions() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();
    fs::write(profile.join("film.mp4"), b"fake").unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 0);
}

#[test]
fn scan_keeps_distinct_stems_next_to_a_collision() {
    let (_tmp, input, output) = make_dirs();
    for p in ["a", "b"] {
        let profile = input.join(p);
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();
    }
    fs::write(input.join("a").join("other.mkv"), b"fake").unwrap();
    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].stem(), "other");
}

#[test]
fn a_folder_inside_a_profile_is_kept_as_the_job_folder() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    let s1 = profile.join("Show").join("Season 1");
    let s2 = profile.join("Show").join("Season 2");
    fs::create_dir_all(&s1).unwrap();
    fs::create_dir_all(&s2).unwrap();
    fs::create_dir_all(profile.join(".hidden")).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();
    fs::write(s1.join("Episode 01.mkv"), b"fake").unwrap();
    fs::write(s2.join("Episode 01.mkv"), b"fake").unwrap();
    fs::write(profile.join(".hidden").join("skip.mkv"), b"fake").unwrap();

    let jobs = scan(&input, &output).unwrap();
    let rel: Vec<_> = jobs.iter().map(|j| j.rel_dir.join(j.stem())).collect();
    assert_eq!(
        rel,
        vec![
            PathBuf::from("film"),
            PathBuf::from("Show/Season 1/Episode 01"),
            PathBuf::from("Show/Season 2/Episode 01"),
        ]
    );

    fs::create_dir_all(output.join("Show").join("Season 1")).unwrap();
    fs::write(
        output.join("Show").join("Season 1").join("Episode 01.mkv"),
        b"done",
    )
    .unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 2);
}

#[test]
fn a_folder_symlinked_back_up_is_not_followed() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();
    std::os::unix::fs::symlink(&profile, profile.join("loop")).unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 1);
}

#[test]
fn a_macos_resource_fork_is_not_a_job() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();
    fs::write(profile.join("._film.mkv"), b"apple double").unwrap();

    let jobs = scan(&input, &output).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].stem(), "film");
}

#[test]
fn a_profile_folder_with_a_non_utf8_name_is_skipped_not_failed() {
    use std::os::unix::ffi::OsStrExt;

    let (_tmp, input, output) = make_dirs();
    let profile = input.join(OsStr::from_bytes(b"Filme_\xe4"));
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();

    assert_eq!(scan(&input, &output).unwrap().len(), 0);
}

#[test]
fn an_unreadable_folder_does_not_stop_the_scan() {
    use std::os::unix::fs::PermissionsExt;

    let (_tmp, input, output) = make_dirs();
    for name in ["a", "b"] {
        let profile = input.join(name);
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join(format!("{name}.mkv")), b"fake").unwrap();
    }

    let locked = input.join("a").join("season");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&locked).is_ok() {
        return; // running as root, where nothing is unreadable
    }

    let jobs = scan(&input, &output).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(jobs.len(), 2);
}

#[test]
fn a_marker_on_one_half_of_a_name_clash_still_stops_the_other() {
    let (_tmp, input, output) = make_dirs();
    for p in ["a", "b"] {
        let profile = input.join(p);
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();
    }

    let temp = crate::resume::TempDir::for_video(&output, "film");
    temp.create_dirs().unwrap();
    fs::write(&temp.failed_path, b"boom").unwrap();
    fs::write(
        &temp.source_id_path,
        crate::resume::source_id(&input.join("a").join("film.mkv")).unwrap(),
    )
    .unwrap();

    // Running b would discard the temp dir the marker of a lives in.
    assert_eq!(scan(&input, &output).unwrap().len(), 0);
}

#[test]
fn failed_marker_only_blocks_the_file_it_was_written_for() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();

    let temp = crate::resume::TempDir::for_video(&output, "film");
    temp.create_dirs().unwrap();
    fs::write(&temp.failed_path, b"boom").unwrap();

    // Marker written for this exact file: blocked.
    fs::write(
        &temp.source_id_path,
        crate::resume::source_id(&profile.join("film.mkv")).unwrap(),
    )
    .unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 0);

    // Marker left over from a different file that had the same name: not blocked.
    fs::write(&temp.source_id_path, "/somewhere/else/film.mkv").unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 1);
}

#[test]
fn a_download_that_failed_for_its_gaps_is_tried_again_once_they_are_filled() {
    use std::os::unix::fs::FileExt;
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
    let source = profile.join("film.mkv");
    let file = fs::File::create(&source).unwrap();
    file.set_len(4 << 20).unwrap();
    file.write_all_at(&vec![7; 1 << 20], 0).unwrap();
    file.write_all_at(&vec![7; 1 << 20], 3 << 20).unwrap();

    let temp = crate::resume::TempDir::for_video(&output, "film");
    temp.create_dirs().unwrap();
    fs::write(
        &temp.source_id_path,
        crate::resume::source_id(&source).unwrap(),
    )
    .unwrap();
    let reason = format!("film.mkv {}", Unfinished::Gaps.reason());
    fs::write(&temp.failed_path, &reason).unwrap();
    assert!(scan(&input, &output).unwrap().is_empty());

    file.write_all_at(&vec![7; 2 << 20], 1 << 20).unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 1);

    fs::write(&temp.failed_path, b"boom").unwrap();
    assert!(scan(&input, &output).unwrap().is_empty());
}

#[test]
fn a_failed_file_is_tried_again_once_its_profile_is_edited() {
    let (_tmp, input, output) = make_dirs();
    let profile = input.join("p");
    fs::create_dir_all(&profile).unwrap();
    let toml = profile.join("encode.toml");
    fs::write(
        &toml,
        b"encoder = \"svt-av1\"\n[encoder_params]\nprest = 6\n",
    )
    .unwrap();
    fs::write(profile.join("film.mkv"), b"fake").unwrap();

    let temp = crate::resume::TempDir::for_video(&output, "film");
    temp.create_dirs().unwrap();
    fs::write(&temp.failed_path, b"Unprocessed tokens: --prest").unwrap();
    fs::write(
        &temp.source_id_path,
        crate::resume::source_id(&profile.join("film.mkv")).unwrap(),
    )
    .unwrap();
    fs::write(
        &temp.failed_profile_path,
        crate::resume::profile_id(&toml).unwrap(),
    )
    .unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 0);

    fs::write(
        &toml,
        b"encoder = \"svt-av1\"\n[encoder_params]\npreset = 6\n",
    )
    .unwrap();
    assert_eq!(scan(&input, &output).unwrap().len(), 1);
}
