use anyhow::{Context, Result};
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::container::{Unfinished, unfinished};
use crate::resume::TempDir;
use crate::status::{Attention, Trouble};

pub const NAME_MAX: usize = 255;
const NOT_UTF8: &str = "its name is not UTF-8";

const EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "mov", "avi", "ts", "m2ts", "mts", "m2t", "flv", "webm", "m4v",
];
const OTHER_VIDEOS: &[&str] = &[
    "mpg", "mpeg", "vob", "wmv", "asf", "3gp", "ogv", "mxf", "rmvb",
];

pub fn fit_name(name: &str, suffix: &str) -> String {
    let mut end = name.len().min(NAME_MAX.saturating_sub(suffix.len()));
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{suffix}", &name[..end])
}

#[derive(Debug)]
pub struct Job {
    pub encode_toml: PathBuf,
    pub source_file: PathBuf,
    pub rel_dir: PathBuf,
    /// Encoded on an earlier run that was stopped before it archived the source.
    pub delivered: bool,
}

impl Job {
    pub fn name(&self) -> String {
        self.rel_dir
            .join(self.source_file.file_name().unwrap_or_default())
            .display()
            .to_string()
    }

    pub fn profile_name(&self) -> String {
        profile_name(&self.encode_toml)
    }

    /// Always UTF-8: `find_video_files` filters non-UTF8 names before Jobs are constructed.
    pub fn stem(&self) -> &str {
        self.source_file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("video")
    }

    pub fn output_dir(&self, output_root: &Path) -> PathBuf {
        output_root.join(&self.rel_dir)
    }
}

pub fn profile_name(encode_toml: &Path) -> String {
    encode_toml
        .parent()
        .and_then(Path::file_name)
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

#[derive(Debug, Default)]
pub struct Scan {
    pub jobs: Vec<Job>,
    pub skipped: Vec<(PathBuf, Attention)>,
}

pub fn path_in(input_dir: &Path, path: &Path) -> String {
    let path = path.strip_prefix(input_dir).unwrap_or(path);
    path.display().to_string()
}

struct Skipped<'a> {
    input_dir: &'a Path,
    list: Vec<(PathBuf, Attention)>,
}

impl Skipped<'_> {
    fn add(&mut self, path: &Path, trouble: Trouble, reason: &str) {
        let entry = Attention {
            name: path_in(self.input_dir, path),
            trouble,
            reason: reason.to_owned(),
        };
        self.list.push((path.to_owned(), entry));
    }

    fn skip(&mut self, path: &Path, reason: &str) {
        report(format!("skipping {}: {reason}", path.display()));
        self.add(path, Trouble::Skipped, reason);
    }
}

pub fn scan(input_dir: &Path, output_dir: &Path) -> Result<Scan> {
    let mut jobs = Vec::new();
    let mut skipped = Skipped {
        input_dir,
        list: Vec::new(),
    };

    let mut profile_dirs: Vec<PathBuf> = std::fs::read_dir(input_dir)
        .with_context(|| format!("read {}", input_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    profile_dirs.sort();

    for profile_dir in profile_dirs {
        let name = profile_dir.file_name().unwrap_or_default();
        let encode_toml = profile_dir.join("encode.toml");
        if name == "processed" || (hidden(name) && !encode_toml.is_file()) {
            continue;
        }
        if profile_dir.is_file() && (is_video(&profile_dir) || other_video(&profile_dir).is_some())
        {
            skipped.skip(
                &profile_dir,
                "a video goes into a folder with an encode.toml",
            );
        }
        if !profile_dir.is_dir() {
            continue;
        }
        if name.to_str().is_none() {
            skipped.skip(&profile_dir, NOT_UTF8);
            continue;
        }

        match std::fs::metadata(&encode_toml) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                skipped.skip(&profile_dir, "its encode.toml is not a file");
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if holds_video(&profile_dir) {
                    skipped.skip(&profile_dir, "it holds videos but no encode.toml");
                }
                continue;
            }
            Err(e) => {
                // Every ext4 file system has one for root alone.
                if name != "lost+found" {
                    skipped.skip(&profile_dir, &e.to_string());
                }
                continue;
            }
        }

        for (source_file, rel_dir) in find_video_files(&profile_dir, &mut skipped) {
            let mut job = Job {
                encode_toml: encode_toml.clone(),
                source_file,
                rel_dir,
                delivered: false,
            };
            if output_exists(&job.output_dir(output_dir), job.stem()) {
                job.delivered = TempDir::for_video(&job.output_dir(output_dir), job.stem())
                    .awaits_archiving(&job.source_file);
                if !job.delivered {
                    report(format!(
                        "[{}] skip: output exists for {}",
                        job.stem(),
                        job.source_file.display()
                    ));
                    skipped.add(
                        &job.source_file,
                        Trouble::Skipped,
                        "the output folder already has a video with this name",
                    );
                    continue;
                }
            }
            jobs.push(job);
        }
    }

    // Before the marker filter: a marker hiding one side of a name clash lets the other
    // side run, and its `claim_source` wipes the temp dir the marker lives in.
    let jobs = drop_name_collisions(jobs, &mut skipped)
        .into_iter()
        .filter(
            |job| match failed_marker(&job.output_dir(output_dir), job) {
                Some(marker) => {
                    report(format!(
                        "[{}] permanently failed - delete {} or change encode.toml to retry",
                        job.stem(),
                        marker.display()
                    ));
                    let reason = std::fs::read_to_string(&marker).unwrap_or_default();
                    skipped.add(
                        &job.source_file,
                        Trouble::Failed,
                        &crate::ext::short_reason(&reason),
                    );
                    false
                }
                None => true,
            },
        )
        .collect();

    Ok(Scan {
        jobs,
        skipped: skipped.list,
    })
}

/// Folder and stem name output, temp dir and archive, so two files sharing both stop.
fn drop_name_collisions(jobs: Vec<Job>, skipped: &mut Skipped) -> Vec<Job> {
    let name = |j: &Job| j.rel_dir.join(j.stem());
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    for job in &jobs {
        *seen.entry(name(job)).or_insert(0) += 1;
    }

    let mut colliding: Vec<PathBuf> = seen
        .into_iter()
        .filter(|(_, n)| *n > 1)
        .map(|(name, _)| name)
        .collect();
    colliding.sort();

    for c in &colliding {
        let files: Vec<&Path> = jobs
            .iter()
            .filter(|j| name(j) == *c)
            .map(|j| j.source_file.as_path())
            .collect();
        let paths: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
        report(format!(
            "[{}] skipping {} files that share this name - they would overwrite each \
             other's output: {}",
            c.display(),
            paths.len(),
            paths.join(", ")
        ));
        for file in &files {
            let others: Vec<String> = files
                .iter()
                .filter(|f| *f != file)
                .map(|f| path_in(skipped.input_dir, f))
                .collect();
            let verb = if others.len() == 1 { "has" } else { "have" };
            let reason = format!("rename it, {} {verb} the same name", others.join(", "));
            skipped.add(file, Trouble::Skipped, &reason);
        }
    }

    jobs.into_iter()
        .filter(|j| !colliding.contains(&name(j)))
        .collect()
}

thread_local! {
    static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn scan_quietly(input_dir: &Path, output_dir: &Path) -> Result<Scan> {
    QUIET.set(true);
    let scan = scan(input_dir, output_dir);
    QUIET.set(false);
    scan
}

pub fn report(message: String) {
    static SEEN: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
    if QUIET.get() {
        return;
    }
    if SEEN
        .lock()
        .map_or(true, |mut seen| seen.insert(message.clone()))
    {
        tracing::warn!("{message}");
    } else {
        tracing::debug!("{message}");
    }
}

fn find_video_files(dir: &Path, skipped: &mut Skipped) -> Vec<(PathBuf, PathBuf)> {
    let mut files = Vec::new();
    collect_video_files(dir, Path::new(""), &mut files, skipped);
    files.sort_by(|a, b| (&a.1, a.0.file_name()).cmp(&(&b.1, b.0.file_name())));
    files
}

fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.contains(&e.to_lowercase().as_str()))
}

fn other_video(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    OTHER_VIDEOS.contains(&ext.as_str()).then_some(ext)
}

fn hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

fn holds_video(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let path = entry.path();
            !hidden(&entry.file_name())
                && if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    holds_video(&path)
                } else {
                    is_video(&path) || other_video(&path).is_some()
                }
        })
}

pub fn video_left(input_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(input_dir) else {
        return true;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if entry.file_name() == "processed" {
            false
        } else if path.is_dir() {
            (!hidden(&entry.file_name()) || path.join("encode.toml").is_file())
                && holds_video(&path)
        } else {
            !hidden(&entry.file_name()) && (is_video(&path) || other_video(&path).is_some())
        }
    })
}

fn collect_video_files(
    dir: &Path,
    rel: &Path,
    files: &mut Vec<(PathBuf, PathBuf)>,
    skipped: &mut Skipped,
) {
    let nested = dir.join("encode.toml");
    if !rel.as_os_str().is_empty() && nested.is_file() {
        report(format!(
            "ignoring {}: only the encode.toml of the profile folder applies",
            nested.display()
        ));
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            skipped.skip(dir, &e.to_string());
            return;
        }
    };

    for entry in entries {
        let Ok(entry) = entry else {
            skipped.skip(dir, "it has a file that can't be read");
            continue;
        };
        let path = entry.path();
        // DirEntry's type does not follow symlinks, so a link back up cannot loop.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            match path.file_name().and_then(|n| n.to_str()) {
                None => skipped.skip(&path, NOT_UTF8),
                Some(name) if name.starts_with('.') => {}
                Some(name) => collect_video_files(&path, &rel.join(name), files, skipped),
            }
            continue;
        }
        if path.is_dir() && !hidden(&entry.file_name()) && holds_video(&path) {
            skipped.skip(&path, "avet doesn't follow links to folders");
        }
        if !path.is_file() {
            continue;
        }
        // macOS writes ._Name.mkv beside Name.mkv; it is metadata, not a video.
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        if let Some(ext) = other_video(&path) {
            skipped.skip(
                &path,
                &format!("avet doesn't read .{ext} files, remux it into MKV first"),
            );
            continue;
        }
        if is_video(&path) {
            // Skip non-UTF8 stems: they'd collide on the fallback name and break temp-dir layout.
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                skipped.skip(&path, NOT_UTF8);
                continue;
            };
            if stem.len() + ".mkv".len() > NAME_MAX {
                skipped.skip(
                    &path,
                    &format!("its output name would be longer than {NAME_MAX} bytes"),
                );
                continue;
            }
            if std::fs::metadata(&path).is_ok_and(|m| m.len() == 0) {
                if !QUIET.get() {
                    tracing::debug!(file = %path.display(), "skip: empty");
                }
                continue;
            }
            files.push((path, rel.to_path_buf()));
        }
    }
}

/// avet never produces an empty output, so one is a leftover, not "already done".
fn output_exists(output_dir: &Path, stem: &str) -> bool {
    let path = output_dir.join(format!("{stem}.mkv"));
    match std::fs::metadata(&path) {
        Ok(m) if m.len() > 0 => true,
        Ok(_) => {
            report(format!(
                "[{stem}] ignoring empty output file {}",
                path.display()
            ));
            false
        }
        Err(_) => false,
    }
}

/// The marker path when this exact source is locked out under this encode.toml; a stem twin does not block.
fn failed_marker(output_dir: &Path, job: &Job) -> Option<PathBuf> {
    let temp = TempDir::for_video(output_dir, job.stem());
    if !temp.failed_path.exists() || temp.failed_under_another_profile(&job.encode_toml) {
        return None;
    }
    let retry = temp.source_replaced(&job.source_file) || gaps_filled(&temp, &job.source_file);
    (!retry).then_some(temp.failed_path)
}

/// A torrent client can fill a gap without changing the size, start and end that identify the source.
fn gaps_filled(temp: &TempDir, source: &Path) -> bool {
    std::fs::read_to_string(&temp.failed_path)
        .is_ok_and(|reason| reason.contains(Unfinished::Gaps.reason()))
        && !matches!(unfinished(source), Ok(Some(Unfinished::Gaps)) | Err(_))
}

pub fn ensure_processed_dir(input_dir: &Path, rel_dir: &Path) -> Result<PathBuf> {
    let processed = input_dir.join("processed").join(rel_dir);
    std::fs::create_dir_all(&processed)
        .with_context(|| format!("create {}", processed.display()))?;
    Ok(processed)
}

#[cfg(test)]
mod tests {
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

        assert!(scan(&input, &output).unwrap().jobs.is_empty());
    }

    #[test]
    fn scan_finds_profile_with_video() {
        let (_tmp, input, output) = make_dirs();
        let profile = input.join("test-profile");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();

        let jobs = scan(&input, &output).unwrap().jobs;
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

        let jobs = scan(&input, &output).unwrap().jobs;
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

        let jobs = scan(&input, &output).unwrap().jobs;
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

        let jobs = scan(&input, &output).unwrap().jobs;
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

        let jobs = scan(&input, &output).unwrap().jobs;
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
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 0);

        let temp = crate::resume::TempDir::for_video(&output, "film");
        temp.claim_source(&source, "film").unwrap();
        temp.mark_delivered(false).unwrap();
        let jobs = scan(&input, &output).unwrap().jobs;
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].delivered);

        fs::write(&source, b"another video").unwrap();
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 0);
    }

    #[test]
    fn an_empty_output_file_is_a_leftover_not_a_finished_encode() {
        let (_tmp, input, output) = make_dirs();
        let profile = input.join("p");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();
        fs::write(output.join("film.mkv"), b"").unwrap();

        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 1);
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

        let jobs = scan(&input, &output).unwrap().jobs;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].stem(), "b".repeat(251));
    }

    #[test]
    fn scan_skips_dir_without_toml() {
        let (_tmp, input, output) = make_dirs();
        let profile = input.join("no-toml");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();

        let jobs = scan(&input, &output).unwrap().jobs;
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
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 0);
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
    fn a_video_is_left_until_it_is_archived() {
        use std::os::unix::ffi::OsStrExt;

        let (_tmp, input, _output) = make_dirs();
        fs::create_dir_all(input.join("processed").join("Show")).unwrap();
        fs::write(input.join("processed/Show/a.mkv"), b"x").unwrap();
        fs::create_dir_all(input.join("p")).unwrap();
        fs::write(input.join("p/encode.toml"), b"").unwrap();
        fs::create_dir_all(input.join(".Trash-1000")).unwrap();
        for hidden in ["._a.mkv", "p/._a.mkv", ".Trash-1000/a.mkv"] {
            fs::write(input.join(hidden), b"x").unwrap();
        }
        assert!(!video_left(&input));
        let latin1 = OsStr::from_bytes(b"p/f\xfcr.mkv");
        for left in ["p/b.mkv", "p/b.wmv", "b.mkv"]
            .map(OsStr::new)
            .into_iter()
            .chain([latin1])
        {
            fs::write(input.join(left), b"x").unwrap();
            assert!(video_left(&input), "{left:?}");
            fs::remove_file(input.join(left)).unwrap();
        }
        assert!(video_left(&input.join("gone")));
    }

    #[test]
    fn scan_drops_same_stem_with_different_extensions() {
        let (_tmp, input, output) = make_dirs();
        let profile = input.join("p");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();
        fs::write(profile.join("film.mp4"), b"fake").unwrap();
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 0);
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
        let jobs = scan(&input, &output).unwrap().jobs;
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

        let jobs = scan(&input, &output).unwrap().jobs;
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
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 2);
    }

    #[test]
    fn a_folder_symlinked_back_up_is_not_followed() {
        let (_tmp, input, output) = make_dirs();
        let profile = input.join("p");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();
        std::os::unix::fs::symlink(&profile, profile.join("loop")).unwrap();
        let scan = scan(&input, &output).unwrap();
        assert_eq!(scan.jobs.len(), 1);
        assert_eq!(scan.skipped.len(), 1);
        assert_eq!(
            scan.skipped[0].1.reason,
            "avet doesn't follow links to folders"
        );
    }

    #[test]
    fn a_macos_resource_fork_is_not_a_job() {
        let (_tmp, input, output) = make_dirs();
        let profile = input.join("p");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();
        fs::write(profile.join("._film.mkv"), b"apple double").unwrap();

        let jobs = scan(&input, &output).unwrap().jobs;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].stem(), "film");
    }

    #[test]
    fn everything_the_scan_leaves_out_is_listed_with_its_reason() {
        let (_tmp, input, output) = make_dirs();
        fs::create_dir_all(input.join("p/s1")).unwrap();
        fs::create_dir_all(input.join("processed")).unwrap();
        fs::create_dir_all(input.join("empty")).unwrap();
        fs::create_dir_all(input.join("bare")).unwrap();
        fs::create_dir_all(input.join(".Trash-1000/files")).unwrap();
        fs::write(input.join("p/encode.toml"), b"").unwrap();
        for file in [
            "loose.mkv",
            "loose.mpg",
            "._loose.mkv",
            ".Trash-1000/files/gone.mkv",
            "bare/film.mkv",
            "processed/old.mkv",
            "p/fine.mkv",
            "p/old.wmv",
            "p/s1/twin.mkv",
            "p/s1/twin.mp4",
            "p/there.mkv",
            "p/broken.mkv",
            "p/notes.txt",
        ] {
            fs::write(input.join(file), b"fake").unwrap();
        }
        fs::write(output.join("there.mkv"), b"fake").unwrap();
        let temp = crate::resume::TempDir::for_video(&output, "broken");
        temp.create_dirs().unwrap();
        fs::write(&temp.failed_path, b"mux failed:\nno track\n").unwrap();

        let scan = scan(&input, &output).unwrap();
        assert_eq!(scan.jobs.len(), 1);
        let mut skipped: Vec<_> = scan
            .skipped
            .iter()
            .map(|(path, e)| {
                assert_eq!(*path, input.join(&e.name));
                (e.name.as_str(), e.trouble, e.reason.as_str())
            })
            .collect();
        skipped.sort_by_key(|(name, ..)| *name);
        use Trouble::{Failed, Skipped};
        assert_eq!(
            skipped,
            [
                ("bare", Skipped, "it holds videos but no encode.toml"),
                (
                    "loose.mkv",
                    Skipped,
                    "a video goes into a folder with an encode.toml"
                ),
                (
                    "loose.mpg",
                    Skipped,
                    "a video goes into a folder with an encode.toml"
                ),
                ("p/broken.mkv", Failed, "mux failed: no track"),
                (
                    "p/old.wmv",
                    Skipped,
                    "avet doesn't read .wmv files, remux it into MKV first"
                ),
                (
                    "p/s1/twin.mkv",
                    Skipped,
                    "rename it, p/s1/twin.mp4 has the same name"
                ),
                (
                    "p/s1/twin.mp4",
                    Skipped,
                    "rename it, p/s1/twin.mkv has the same name"
                ),
                (
                    "p/there.mkv",
                    Skipped,
                    "the output folder already has a video with this name"
                ),
            ]
        );
    }

    #[test]
    fn a_profile_folder_with_a_non_utf8_name_is_skipped_not_failed() {
        use std::os::unix::ffi::OsStrExt;

        let (_tmp, input, output) = make_dirs();
        let profile = input.join(OsStr::from_bytes(b"Filme_\xe4"));
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("encode.toml"), b"encoder = \"svt-av1\"\n").unwrap();
        fs::write(profile.join("film.mkv"), b"fake").unwrap();

        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 0);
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

        let locked = ["a/season", "c", "lost+found"].map(|name| input.join(name));
        for dir in &locked {
            fs::create_dir_all(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).unwrap();
        }
        if fs::read_dir(&locked[0]).is_ok() {
            return; // running as root, where nothing is unreadable
        }

        let scan = scan(&input, &output).unwrap();
        for dir in &locked {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(scan.jobs.len(), 2);
        let skipped: Vec<_> = scan.skipped.iter().map(|(_, e)| e.name.as_str()).collect();
        assert_eq!(skipped, ["a/season", "c"]);
        assert!(scan.skipped[1].1.reason.contains("Permission denied"));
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
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 0);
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
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 0);

        // Marker left over from a different file that had the same name: not blocked.
        fs::write(&temp.source_id_path, "/somewhere/else/film.mkv").unwrap();
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 1);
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
        assert!(scan(&input, &output).unwrap().jobs.is_empty());

        file.write_all_at(&vec![7; 2 << 20], 1 << 20).unwrap();
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 1);

        fs::write(&temp.failed_path, b"boom").unwrap();
        assert!(scan(&input, &output).unwrap().jobs.is_empty());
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
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 0);

        fs::write(
            &toml,
            b"encoder = \"svt-av1\"\n[encoder_params]\npreset = 6\n",
        )
        .unwrap();
        assert_eq!(scan(&input, &output).unwrap().jobs.len(), 1);
    }
}
