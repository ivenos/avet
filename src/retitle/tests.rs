use super::*;

#[test]
fn retitle_takes_a_profile_apply_and_paths() {
    let parse =
        |args: &[&str]| Options::parse(&args.iter().map(OsString::from).collect::<Vec<_>>());
    assert_eq!(
        parse(&["--profile", "input/films", "--apply", "a.mkv", "dir"]).unwrap(),
        Options {
            profile: Some("input/films".into()),
            apply: true,
            paths: vec!["a.mkv".into(), "dir".into()],
        }
    );
    assert_eq!(
        parse(&["--", "--apply"]).unwrap().paths,
        [PathBuf::from("--apply")]
    );
    assert!(parse(&[]).is_err());
    assert!(parse(&["--apply"]).is_err());
    assert!(parse(&["--profile"]).is_err());
    assert!(parse(&["--bogus", "a.mkv"]).is_err());
}

fn stream(kind: &str, codec: &str, layout: Option<&str>, title: Option<&str>) -> Stream {
    Stream {
        codec_type: Some(kind.into()),
        codec_name: codec.into(),
        profile: None,
        sample_fmt: "fltp".into(),
        channels: Some(6),
        channel_layout: layout.map(str::to_owned),
        tags: Tags {
            title: title.map(str::to_owned),
        },
        disposition: Flags::default(),
    }
}

#[test]
fn only_tracks_whose_title_changes_are_listed_and_edited() {
    let probe = Probe {
        streams: vec![
            stream("video", "av1", None, None),
            stream("audio", "opus", Some("5.1"), Some("Deutsch DD 5.1 (Opus)")),
            stream(
                "audio",
                "eac3",
                Some("5.1(side)"),
                Some("Dolby Digital Plus 5.1"),
            ),
            stream("audio", "opus", Some("stereo"), Some("Opus")),
            stream("subtitle", "subrip", None, Some("English")),
            stream("subtitle", "hdmv_pgs_subtitle", None, Some("PGS")),
        ],
    };
    let templates = Templates {
        audio: Some(crate::title::DEFAULT_AUDIO.into()),
        subtitles: Some("{title}".into()),
    };
    let changes = changes(probe, &templates);
    assert_eq!(
        changes.iter().map(describe).collect::<Vec<_>>(),
        [
            "  audio track 0: \"Deutsch DD 5.1 (Opus)\" -> \"Dolby Digital 5.1 (Opus)\"",
            "  audio track 2: \"Opus\" -> \"Opus 2.0\"",
        ]
    );
    assert_eq!(
        mkvpropedit_args(&changes),
        [
            "--edit",
            "track:a1",
            "--set",
            "name=Dolby Digital 5.1 (Opus)",
            "--edit",
            "track:a3",
            "--set",
            "name=Opus 2.0",
        ]
    );
}

#[test]
fn a_kind_without_a_template_keeps_its_titles_and_an_empty_title_is_deleted() {
    let probe = Probe {
        streams: vec![
            stream("audio", "opus", Some("5.1"), Some("Opus")),
            stream("subtitle", "subrip", None, Some("English")),
        ],
    };
    let templates = Templates {
        audio: None,
        subtitles: Some("{flags}".into()),
    };
    let changes = changes(probe, &templates);
    assert_eq!(
        changes.iter().map(describe).collect::<Vec<_>>(),
        ["  subtitle track 0: \"English\" -> no title"]
    );
    assert_eq!(
        mkvpropedit_args(&changes),
        ["--edit", "track:s1", "--delete", "name"]
    );
}

#[test]
fn a_folder_gives_its_linked_files_but_not_its_linked_folders() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, other) = (dir.path().join("lib"), dir.path().join("other"));
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    for file in [lib.join("a.mkv"), lib.join(".b.mkv"), other.join("c.mkv")] {
        std::fs::write(file, b"").unwrap();
    }
    std::os::unix::fs::symlink(other.join("c.mkv"), lib.join("link.mkv")).unwrap();
    std::os::unix::fs::symlink(&other, lib.join("shelf")).unwrap();
    let mut files = Vec::new();
    collect(&lib, &mut files);
    assert_eq!(files, [lib.join("a.mkv"), lib.join("link.mkv")]);
}
