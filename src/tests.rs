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
