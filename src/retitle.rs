use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::title::{Disposition, Kind, Track};

#[derive(Debug, PartialEq)]
pub struct Options {
    pub profile: Option<PathBuf>,
    pub apply: bool,
    pub paths: Vec<PathBuf>,
}

impl Options {
    pub fn parse(args: &[OsString]) -> Result<Self> {
        let mut options = Options {
            profile: None,
            apply: false,
            paths: Vec::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--apply" {
                options.apply = true;
            } else if arg == "--profile" {
                let profile = args
                    .next()
                    .context("--profile needs a profile folder or its encode.toml")?;
                options.profile = Some(profile.into());
            } else if arg == "--" {
                options.paths.extend(args.by_ref().map(PathBuf::from));
            } else if arg.as_encoded_bytes().starts_with(b"-") {
                bail!("avet retitle has no option {}", arg.to_string_lossy());
            } else {
                options.paths.push(arg.into());
            }
        }
        if options.paths.is_empty() {
            bail!("avet retitle needs a file or folder");
        }
        Ok(options)
    }
}

struct Templates {
    audio: Option<String>,
    subtitles: Option<String>,
}

fn templates(profile: Option<&Path>) -> Result<Templates> {
    let Some(profile) = profile else {
        return Ok(Templates {
            audio: Some(crate::title::DEFAULT_AUDIO.into()),
            subtitles: Some(crate::title::DEFAULT_SUBTITLES.into()),
        });
    };
    let toml = if profile.is_dir() {
        profile.join("encode.toml")
    } else {
        profile.to_path_buf()
    };
    let config = Config::from_file(&toml)?;
    Ok(Templates {
        audio: config.audio.title,
        subtitles: config.subtitles.title,
    })
}

pub fn run(options: &Options) -> Result<bool> {
    let templates = templates(options.profile.as_deref())?;
    if templates.audio.is_none() && templates.subtitles.is_none() {
        eprintln!("the profile has no title template, so no track gets a new title");
        return Ok(true);
    }
    let mut files = Vec::new();
    let mut ok = true;
    for path in &options.paths {
        if path.is_dir() {
            collect(path, &mut files);
        } else if is_matroska(path) && path.is_file() {
            files.push(path.clone());
        } else {
            eprintln!("{}: not a folder or .mkv file", path.display());
            ok = false;
        }
    }
    for file in files {
        if let Err(e) = retitle_file(&file, &templates, options.apply) {
            eprintln!("{}: {e:#}", file.display());
            ok = false;
        }
    }
    Ok(ok)
}

fn is_matroska(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mkv"))
}

/// avet's work folders `.avet_<name>` are hidden and hold unfinished files.
fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = match std::fs::read_dir(dir) {
        Ok(entries) => entries.filter_map(Result::ok).collect(),
        Err(e) => {
            eprintln!("{}: {e}", dir.display());
            return;
        }
    };
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => collect(&path, files),
            Ok(t) if t.is_file() && is_matroska(&path) => files.push(path),
            _ => {}
        }
    }
}

#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    streams: Vec<Stream>,
}

#[derive(Deserialize)]
struct Stream {
    codec_type: Option<String>,
    #[serde(default)]
    codec_name: String,
    profile: Option<String>,
    channels: Option<u32>,
    channel_layout: Option<String>,
    #[serde(default)]
    tags: Tags,
    #[serde(default)]
    disposition: Flags,
}

#[derive(Deserialize, Default)]
struct Tags {
    title: Option<String>,
}

#[derive(Deserialize, Default)]
struct Flags {
    #[serde(default)]
    forced: i32,
    #[serde(default)]
    hearing_impaired: i32,
    #[serde(default)]
    visual_impaired: i32,
    #[serde(default)]
    comment: i32,
}

struct Change {
    kind: Kind,
    number: usize,
    old: Option<String>,
    new: String,
}

fn changes(probe: Probe, templates: &Templates) -> Vec<Change> {
    let (mut audio, mut subtitles) = (0, 0);
    let mut changes = Vec::new();
    for stream in probe.streams {
        let (kind, counter, template) = match stream.codec_type.as_deref() {
            Some("audio") => (Kind::Audio, &mut audio, &templates.audio),
            Some("subtitle") => (Kind::Subtitles, &mut subtitles, &templates.subtitles),
            _ => continue,
        };
        let number = *counter;
        *counter += 1;
        let Some(template) = template else { continue };
        let new = crate::title::retitle(
            template,
            &Track {
                kind,
                codec: &stream.codec_name,
                profile: stream.profile.as_deref(),
                layout: stream.channel_layout.as_deref(),
                channels: stream.channels,
                title: stream.tags.title.as_deref(),
                disposition: Disposition {
                    forced: stream.disposition.forced != 0,
                    hearing_impaired: stream.disposition.hearing_impaired != 0,
                    comment: stream.disposition.comment != 0,
                    visual_impaired: stream.disposition.visual_impaired != 0,
                },
            },
        );
        if stream.tags.title.as_deref().unwrap_or_default() != new {
            changes.push(Change {
                kind,
                number,
                old: stream.tags.title,
                new,
            });
        }
    }
    changes
}

fn describe(change: &Change) -> String {
    let kind = match change.kind {
        Kind::Audio => "audio",
        Kind::Subtitles => "subtitle",
    };
    let quoted = |title: Option<&str>| {
        title
            .filter(|t| !t.is_empty())
            .map_or_else(|| "no title".to_string(), |t| format!("\"{t}\""))
    };
    format!(
        "  {kind} track {}: {} -> {}",
        change.number,
        quoted(change.old.as_deref()),
        quoted(Some(&change.new))
    )
}

/// `track:a1` is mkvpropedit's first audio track, in the order ffprobe lists them.
fn mkvpropedit_args(changes: &[Change]) -> Vec<String> {
    let mut args = Vec::new();
    for change in changes {
        let kind = match change.kind {
            Kind::Audio => 'a',
            Kind::Subtitles => 's',
        };
        args.extend([
            "--edit".into(),
            format!("track:{kind}{}", change.number + 1),
        ]);
        if change.new.is_empty() {
            args.extend(["--delete".into(), "name".into()]);
        } else {
            args.extend(["--set".into(), format!("name={}", change.new)]);
        }
    }
    args
}

fn retitle_file(file: &Path, templates: &Templates, apply: bool) -> Result<()> {
    let probe: Probe = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name,profile,channels,channel_layout:stream_tags=title:stream_disposition=forced,hearing_impaired,visual_impaired,comment",
            "-of",
            "json",
        ],
        file,
    )
    .context("read the tracks")?;
    let changes = changes(probe, templates);
    if changes.is_empty() {
        return Ok(());
    }
    if apply {
        // mkvpropedit reads an argument that starts with @ as a file of options.
        let target = if file.is_relative() {
            Path::new(".").join(file)
        } else {
            file.to_path_buf()
        };
        let mut cmd = crate::ext::mkvpropedit();
        cmd.arg(&target).args(mkvpropedit_args(&changes));
        crate::ext::mkvmerge_output(&mut cmd, 300, "mkvpropedit")?;
    }
    println!("{}", file.display());
    for change in &changes {
        println!("{}", describe(change));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
}
