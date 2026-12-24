use anyhow::{Context, Result};
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::container::{Unfinished, unfinished};
use crate::resume::TempDir;

pub const NAME_MAX: usize = 255;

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

pub fn scan(input_dir: &Path, output_dir: &Path) -> Result<Vec<Job>> {
    let mut jobs = Vec::new();

    let mut profile_dirs: Vec<PathBuf> = std::fs::read_dir(input_dir)
        .with_context(|| format!("read {}", input_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    profile_dirs.sort();

    for profile_dir in profile_dirs {
        if profile_dir.is_file() && is_video(&profile_dir) {
            report(format!(
                "skipping {}: a video goes into a folder with an encode.toml",
                profile_dir.display()
            ));
        }
        if !profile_dir.is_dir() || profile_dir.file_name() == Some(OsStr::new("processed")) {
            continue;
        }
        if profile_dir.file_name().and_then(OsStr::to_str).is_none() {
            report(format!(
                "skipping profile folder with non-UTF8 name: {}",
                profile_dir.display()
            ));
            continue;
        }

        let encode_toml = profile_dir.join("encode.toml");
        if !encode_toml.is_file() {
            if encode_toml.exists() {
                report(format!(
                    "skipping {}: its encode.toml is not a file",
                    profile_dir.display()
                ));
            } else if holds_video(&profile_dir) {
                report(format!(
                    "skipping {}: it holds videos but no encode.toml",
                    profile_dir.display()
                ));
            }
            continue;
        }

        for (source_file, rel_dir) in find_video_files(&profile_dir) {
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
                    continue;
                }
            }
            jobs.push(job);
        }
    }

    // Before the marker filter: a marker hiding one side of a name clash lets the other
    // side run, and its `claim_source` wipes the temp dir the marker lives in.
    let jobs = drop_name_collisions(jobs)
        .into_iter()
        .filter(
            |job| match failed_marker(&job.output_dir(output_dir), job) {
                Some(marker) => {
                    report(format!(
                        "[{}] permanently failed - delete {} or change encode.toml to retry",
                        job.stem(),
                        marker.display()
                    ));
                    false
                }
                None => true,
            },
        )
        .collect();

    Ok(jobs)
}

/// Folder and stem name output, temp dir and archive, so two files sharing both stop.
fn drop_name_collisions(jobs: Vec<Job>) -> Vec<Job> {
    let name = |j: &Job| j.rel_dir.join(j.stem());
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    for job in &jobs {
        *seen.entry(name(job)).or_insert(0) += 1;
    }

    let colliding: Vec<PathBuf> = seen
        .into_iter()
        .filter(|(_, n)| *n > 1)
        .map(|(name, _)| name)
        .collect();

    for c in &colliding {
        let paths: Vec<String> = jobs
            .iter()
            .filter(|j| name(j) == *c)
            .map(|j| j.source_file.display().to_string())
            .collect();
        report(format!(
            "[{}] skipping {} files that share this name - they would overwrite each \
             other's output: {}",
            c.display(),
            paths.len(),
            paths.join(", ")
        ));
    }

    jobs.into_iter()
        .filter(|j| !colliding.contains(&name(j)))
        .collect()
}

thread_local! {
    static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn scan_quietly(input_dir: &Path, output_dir: &Path) -> Result<Vec<Job>> {
    QUIET.set(true);
    let jobs = scan(input_dir, output_dir);
    QUIET.set(false);
    jobs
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

fn find_video_files(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut files = Vec::new();
    collect_video_files(dir, Path::new(""), &mut files);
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

fn holds_video(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let path = entry.path();
            let hidden = entry
                .file_name()
                .to_str()
                .is_none_or(|n| n.starts_with('.'));
            !hidden
                && if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    holds_video(&path)
                } else {
                    is_video(&path)
                }
        })
}

fn collect_video_files(dir: &Path, rel: &Path, files: &mut Vec<(PathBuf, PathBuf)>) {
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
            report(format!("skipping {}: {e}", dir.display()));
            return;
        }
    };

    for entry in entries {
        let Ok(entry) = entry else {
            report(format!("skipping an unreadable entry in {}", dir.display()));
            continue;
        };
        let path = entry.path();
        // DirEntry's type does not follow symlinks, so a link back up cannot loop.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            match path.file_name().and_then(|n| n.to_str()) {
                None => report(format!(
                    "skipping folder with non-UTF8 name: {}",
                    path.display()
                )),
                Some(name) if name.starts_with('.') => {}
                Some(name) => collect_video_files(&path, &rel.join(name), files),
            }
            continue;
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
            report(format!(
                "skipping {}: avet doesn't read .{ext} files, remux it into MKV first",
                path.display()
            ));
            continue;
        }
        if is_video(&path) {
            // Skip non-UTF8 stems: they'd collide on the fallback name and break temp-dir layout.
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                report(format!(
                    "skipping file with non-UTF8 name: {}",
                    path.display()
                ));
                continue;
            };
            if stem.len() + ".mkv".len() > NAME_MAX {
                report(format!(
                    "skipping {}: its output name would be longer than {NAME_MAX} bytes",
                    path.display()
                ));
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
mod tests;
