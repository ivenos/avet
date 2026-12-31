use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::JobContext;
use super::failure::{RETRIES, Transient};
use super::remux::{realign_copied_video, refuse_short_copy, track_types};
use super::timing::set_default_duration;
use crate::config::Config;
use crate::resume::TempDir;
use crate::scanner::Job;
use crate::{audio, encode};

pub(super) struct MuxVideo<'a> {
    /// The merged encode (run), or the source or its Matroska copy (run_copy).
    pub(super) path: &'a Path,
    pub(super) args: Vec<String>,
    pub(super) tracks_shift_ms: i64,
    pub(super) source_shift_ms: i64,
    pub(super) chapter_shift_ms: i64,
    /// Timecodes v2 file replacing the encode's constant frame rate, and the source's frame rate.
    pub(super) timestamps: Option<(&'a Path, (u32, u32))>,
    /// Delete `path` after muxing; true only when it is avet's own temp file.
    pub(super) remove: bool,
    /// Frames the finished file has to hold; None for `video = copy`.
    pub(super) expected_frames: Option<u64>,
    /// Whether mkvmerge tells a read error from the end of the source: only its Matroska reader does.
    pub(super) reports_read_errors: bool,
    /// None for `video = copy` and without `avet.provenance`.
    pub(super) tags: Option<crate::provenance::Tags>,
    /// None for `video = copy`, which keeps them in the video.
    pub(super) captions: Option<crate::subtitle::Captions>,
}

pub(super) fn finalize(
    job: &Job,
    ctx: &JobContext,
    config: &Config,
    temp: &TempDir,
    audio_plan: &audio::AudioPlan,
    subtitles: &crate::subtitle::SubtitlePlan,
    video: MuxVideo<'_>,
    started: Instant,
    details: &[String],
) -> Result<()> {
    let stem = job.stem();
    crate::status::step(crate::status::Step::Audio);
    audio::extract(
        &job.source_file,
        &temp.tracks_path,
        audio_plan,
        &subtitles.extract,
    )?;
    let languages = audio::Languages::probe(&job.source_file)?;

    let final_output = job.output_dir(&ctx.output_dir).join(format!("{stem}.mkv"));
    // An empty file is a leftover, not a result; the scanner ignores it for the same reason.
    match std::fs::metadata(&final_output) {
        Ok(m) if m.len() > 0 => bail!("output already exists: {}", final_output.display()),
        Ok(_) => tracing::warn!("[{stem}] replacing empty {}", final_output.display()),
        Err(_) => {}
    }

    // Into the temp dir first: the next scan reads a half-written output as "already done".
    crate::status::step(crate::status::Step::Mux);
    tracing::debug!("[{stem}] muxing to {}", final_output.display());
    // mkvmerge writes through an existing file, and a stopped publish leaves this name on the output.
    if let Err(e) = std::fs::remove_file(&temp.mux_path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e).with_context(|| format!("remove {}", temp.mux_path.display()));
    }
    let mut sources = audio::Sources::new(audio_plan, subtitles);
    if let Some(title) = languages.title() {
        // mkvmerge reads an argument that starts with @ as a file of options.
        let path = temp.path.join("title.json");
        crate::resume::write_atomic(&path, &serde_json::to_vec(&["--title", title])?)?;
        let mut options = std::ffi::OsString::from("@");
        options.push(&path);
        sources.tracks_options.push(options);
    }
    sources.strip(&job.source_file, &config.avet.strip, subtitles.keeps_ass)?;
    sources.captions = video.captions;
    if config.avet.provenance {
        let name = job
            .source_file
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        if let Some(tags) = &video.tags {
            let path = temp.path.join("tags_video.xml");
            tags.write(&path)?;
            audio::Sources::add_tags(&mut sources.video_options, 0, &path);
        }
        for (tid, tags) in audio_plan.provenance(&name) {
            let path = temp.path.join(format!("tags_audio_{tid}.xml"));
            tags.write(&path)?;
            audio::Sources::add_tags(&mut sources.tracks_options, tid, &path);
        }
    }
    let from_tracks = audio::mux_final(
        video.path,
        &video.args,
        video.timestamps.map(|(path, _)| path),
        &temp.tracks_path,
        &languages.of_tracks(audio_plan, &subtitles.extract),
        &job.source_file,
        languages.video(),
        video.tracks_shift_ms,
        video.source_shift_ms,
        video.chapter_shift_ms,
        &sources,
        &temp.mux_path,
    )?;
    if video.expected_frames.is_none() {
        if !track_types(&temp.mux_path)?.iter().any(|t| t == "video") {
            encode::refuse_lost_video(&job.source_file)?;
        }
        realign_copied_video(
            &job.source_file,
            video.path,
            temp,
            stem,
            from_tracks.as_deref(),
        )?;
    }
    if let Some((_, fps)) = video.timestamps
        && let Err(e) = set_default_duration(&temp.mux_path, fps)
    {
        tracing::warn!("[{stem}] could not set the frame rate in the track header: {e:#}");
    }
    if let Err(e) = crate::mkv::trim_av1_codec_private(&temp.mux_path) {
        tracing::warn!(
            "[{stem}] could not remove frame metadata from the AV1 codec private data: {e:#}"
        );
    }

    if video.remove {
        let _ = std::fs::remove_file(video.path);
    }

    crate::status::step(crate::status::Step::Check);
    tracing::debug!("[{stem}] validating output");
    encode::validate_output(&temp.mux_path, video.expected_frames)?;
    if video.expected_frames.is_none() {
        encode::validate_copied_video(&temp.mux_path, &job.source_file)?;
        if !video.reports_read_errors {
            refuse_short_copy(&job.source_file, temp)?;
        }
    }

    if !temp.source_unchanged(&job.source_file) {
        return Err(anyhow::Error::new(Transient).context(format!(
            "{} changed during the encode",
            job.source_file.display()
        )));
    }
    // mkvmerge does not fsync, and the source is archived right after the rename.
    std::fs::File::open(&temp.mux_path)
        .and_then(|f| f.sync_all())
        .with_context(|| format!("flush {}", temp.mux_path.display()))?;
    let bytes = |path: &Path| std::fs::metadata(path).map_or(0, |m| m.len());
    let (source_bytes, output_bytes) = (bytes(&job.source_file), bytes(&temp.mux_path));
    // Before the rename: the scanner skips an output without the marker and leaves its source.
    temp.mark_delivered(config.avet.keep_temp)?;
    if let Err(e) = publish(&temp.mux_path, &final_output, stem) {
        let _ = std::fs::remove_file(&temp.delivered_path);
        return Err(e);
    }
    // The archived source can sit on another file system, whose rename may reach the disk first.
    sync_dir(&final_output);

    // The chunks go first, before a copy to another disk that a stop could cut
    // short; what is left of the temp dir has the next scan finish the archiving.
    if !config.avet.keep_temp
        && let Err(e) = temp.clear_work()
    {
        tracing::error!(
            "[{stem}] could not clear temp dir {}: {e:#}",
            temp.path.display()
        );
    }
    let archived = archive_source(job, ctx);
    if let Err(e) = archived
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e:#}"))
        .and_then(|_| temp.finish_delivery())
    {
        tracing::error!(
            "[{stem}] output is in place, but archiving the source failed - trying again on the next scan: {e:#}"
        );
    }

    if output_bytes > source_bytes && format_size(output_bytes) != format_size(source_bytes) {
        tracing::warn!(
            "[{stem}] the output is larger than the source: {} against {}",
            format_size(output_bytes),
            format_size(source_bytes)
        );
    }
    let secs = started.elapsed().as_secs();
    crate::status::finished(source_bytes, output_bytes, secs);
    let summary = done_summary(source_bytes, output_bytes, secs, details);
    tracing::info!("[{stem}] done: {summary}");
    // Otherwise finish_delivery runs it once the source is archived.
    if let Ok(source) = archived {
        crate::done_command::run(stem, &job.encode_toml, &source, Ok(&final_output));
    }
    let sizes = (source_bytes, output_bytes);
    crate::notify::finished(&config.avet.notify, &job.name(), &summary, sizes, secs);
    Ok(())
}

fn refuse_finished_output(path: &Path) -> Result<()> {
    match std::fs::metadata(path) {
        Ok(m) if m.len() > 0 => bail!("output already exists: {}", path.display()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("read {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// link(2) fails on a name that exists, where rename(2) replaces it.
fn publish(from: &Path, to: &Path, stem: &str) -> Result<()> {
    for _ in 0..2 {
        match std::fs::hard_link(from, to) {
            Ok(()) => {
                if let Err(e) = std::fs::remove_file(from) {
                    tracing::warn!("[{stem}] could not remove {}: {e}", from.display());
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                refuse_finished_output(to)?;
                std::fs::remove_file(to)
                    .with_context(|| format!("replace empty {}", to.display()))?;
            }
            Err(_) => break,
        }
    }
    rename_unless_finished(from, to)
}

/// For a file system without hard links.
fn rename_unless_finished(from: &Path, to: &Path) -> Result<()> {
    refuse_finished_output(to)?;
    std::fs::rename(from, to)
        .with_context(|| format!("move {} to {}", from.display(), to.display()))
}

pub fn done_summary(source_bytes: u64, output_bytes: u64, secs: u64, details: &[String]) -> String {
    let mut summary = format!(
        "{} to {}",
        format_size(source_bytes),
        format_size(output_bytes)
    );
    if source_bytes > 0 {
        summary.push_str(&format!(
            " ({:.0}% of the source)",
            output_bytes as f64 * 100.0 / source_bytes as f64
        ));
    }
    summary.push_str(&format!(" in {}", format_duration(secs)));
    for detail in details {
        summary.push_str(", ");
        summary.push_str(detail);
    }
    summary
}

pub fn format_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb < 1000.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.2} GB", mb / 1000.0)
    }
}

pub fn format_duration(secs: u64) -> String {
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m{s:02}s"),
        (h, m, _) => format!("{h}h{m:02}m"),
    }
}

pub fn finish_delivery(job: &Job, ctx: &JobContext) -> Result<()> {
    let stem = job.stem();
    tracing::info!("[{stem}] already encoded - archiving the source");
    let output_dir = job.output_dir(&ctx.output_dir);
    let archived = archive_source(job, ctx).and_then(|source| {
        let cleared = TempDir::for_video(&output_dir, stem).finish_delivery();
        let output = output_dir.join(format!("{stem}.mkv"));
        crate::done_command::run(stem, &job.encode_toml, &source, Ok(&output));
        cleared
    });
    match &archived {
        Ok(()) => RETRIES.clear(job),
        Err(e) => {
            RETRIES.failed(
                &job.source_file,
                crate::resume::profile_id(&job.encode_toml).as_deref(),
                &format!("the video is done, but archiving its source failed: {e:#}"),
                ctx.poll,
                Instant::now(),
            );
        }
    }
    archived
}

/// Never over an existing file: two seasons can each have an `Episode 01.mkv`.
fn archive_source(job: &Job, ctx: &JobContext) -> Result<PathBuf> {
    let processed_dir = crate::scanner::ensure_processed_dir(&ctx.input_dir, &job.rel_dir)?;
    let name = job
        .source_file
        .file_name()
        .context("source has no file name")?;
    let dest = free_path(&processed_dir.join(name))?;

    move_file(&job.source_file, &dest).with_context(|| {
        format!(
            "move source: {} to {}",
            job.source_file.display(),
            dest.display()
        )
    })?;
    if dest.file_name() != Some(name) {
        tracing::info!(
            "[{}] archived as {}, the name was taken",
            job.stem(),
            dest.display()
        );
    }
    remove_emptied_dirs(job);
    Ok(dest)
}

/// A profile or `processed/` can be a mount of its own, and rename(2) stops at one.
fn move_file(from: &Path, to: &Path) -> Result<()> {
    match std::fs::rename(from, to) {
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {}
        other => return Ok(other?),
    }
    let part = to.with_file_name(crate::scanner::fit_name(
        &to.file_name().unwrap_or_default().to_string_lossy(),
        ".part",
    ));
    let copied = copy_to_new(from, &part).and_then(|()| std::fs::rename(&part, to));
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&part);
        return Err(e).context("copy across file systems");
    }
    sync_dir(to);
    remove_original(from, to)
}

/// `std::fs::copy` opens the target without O_EXCL and so writes through a symlink there.
fn copy_to_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut source = std::fs::File::open(from)?;
    let permissions = source.metadata()?.permissions();
    let _ = std::fs::remove_file(to);
    let mut copy = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(permissions.mode())
        .open(to)?;
    copy.set_permissions(permissions)?;
    std::io::copy(&mut source, &mut copy)?;
    copy.sync_all()
}

fn remove_original(from: &Path, copy: &Path) -> Result<()> {
    match std::fs::remove_file(from) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            let _ = std::fs::remove_file(copy);
            Err(e).context("remove the original after copying it")
        }
        _ => Ok(()),
    }
}

/// Best effort: not every network file system can sync a directory.
fn sync_dir(entry: &Path) {
    if let Some(dir) = entry.parent() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
}

fn remove_emptied_dirs(job: &Job) {
    let Some(profile) = job.encode_toml.parent() else {
        return;
    };
    let mut dir = job.source_file.parent();
    while let Some(d) = dir.filter(|d| *d != profile && d.starts_with(profile)) {
        if std::fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

/// `path` if free, else the same name with a `.2`, `.3`, ... before the extension.
fn free_path(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        return Ok(path.to_path_buf());
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for n in 2..=1000u32 {
        let candidate = dir.join(crate::scanner::fit_name(&stem, &format!(".{n}{ext}")));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    bail!("no free name for {} after 1000 tries", path.display())
}

#[cfg(test)]
mod tests {
    use super::super::failure::is_transient;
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
    fn the_done_line_gives_both_sizes_the_share_and_the_time() {
        let details = ["encoded at 14.3 fps".to_string()];
        assert_eq!(
            done_summary(4_521_000_000, 1_210_000_000, 11_532, &details),
            "4.52 GB to 1.21 GB (27% of the source) in 3h12m, encoded at 14.3 fps"
        );
        assert_eq!(
            done_summary(150_000, 420_000, 7, &[]),
            "0.1 MB to 0.4 MB (280% of the source) in 7s"
        );
        assert_eq!(
            done_summary(0, 420_000, 725, &[]),
            "0.0 MB to 0.4 MB in 12m05s"
        );
        assert_eq!(
            [
                format_duration(0),
                format_duration(3600),
                format_duration(86_399)
            ],
            ["0s", "1h00m", "23h59m"]
        );
    }
}
