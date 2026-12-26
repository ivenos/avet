use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

/// Missing, empty or damaged reads as the default; the fingerprint would never clear a leftover.
fn load_json_or_default<T: DeserializeOwned + Default>(path: &Path, what: &str) -> Result<T> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e).with_context(|| format!("read {what}: {}", path.display())),
    };
    if raw.trim().is_empty() {
        tracing::warn!("{} is empty - starting {what} over", path.display());
        return Ok(T::default());
    }
    match serde_json::from_str(&raw) {
        Ok(state) => Ok(state),
        Err(e) => {
            tracing::warn!("{} is damaged ({e}) - starting {what} over", path.display());
            Ok(T::default())
        }
    }
}

/// Temp file + rename, flushed first, or a power loss leaves zero bytes behind.
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;

    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    // create_new does not follow a symlink at the name.
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))
        .and_then(|mut f| {
            f.write_all(data)
                .with_context(|| format!("write {}", tmp.display()))?;
            f.sync_all()
                .with_context(|| format!("flush {} to disk", tmp.display()))
        })
        .and_then(|()| {
            std::fs::rename(&tmp, path)
                .with_context(|| format!("rename {} to {}", tmp.display(), path.display()))
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_atomic(path, serde_json::to_string_pretty(value)?.as_bytes())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SceneEntry {
    pub index: usize,
    pub start_frame: u64,
    pub end_frame: u64,
}

impl SceneEntry {
    pub fn frame_count(&self) -> u64 {
        self.end_frame - self.start_frame + 1
    }

    pub fn padded_index(&self) -> String {
        format!("{:05}", self.index + 1)
    }
}

pub fn read_scenes(path: &Path) -> Result<Vec<SceneEntry>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("read scenes.json: {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parse scenes.json: {}", path.display()))
}

pub fn write_scenes(path: &Path, scenes: &[SceneEntry]) -> Result<()> {
    write_json_atomic(path, &scenes)
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ChunkInfo {
    pub frames: u64,
    pub size_bytes: u64,
}

#[derive(Debug, Deserialize, Serialize, Default)]
pub struct DoneState {
    pub chunks: HashMap<String, ChunkInfo>,
}

pub struct DoneFile {
    pub path: PathBuf,
    pub state: Mutex<DoneState>,
}

impl DoneFile {
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let state = load_json_or_default(path, "done.json")?;
        Ok(Self {
            path: path.to_owned(),
            state: Mutex::new(state),
        })
    }

    /// `frames` too: scenes.json can be re-detected with other boundaries while done.json
    /// survives, and then the chunk holds the wrong range at a coincidentally equal size.
    pub fn is_done(&self, chunk_key: &str, chunk_path: &Path, frames: u64) -> bool {
        let expected = match self.state.lock().unwrap().chunks.get(chunk_key) {
            Some(info) if info.frames == frames => info.size_bytes,
            _ => return false,
        };
        matches!(std::fs::metadata(chunk_path), Ok(m) if m.len() == expected && expected > 0)
    }

    pub fn mark_done(&self, chunk_key: &str, frames: u64, size_bytes: u64) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state
            .chunks
            .insert(chunk_key.to_owned(), ChunkInfo { frames, size_bytes });
        write_json_atomic(&self.path, &*state)
    }
}

/// A bare number: solved before the score was kept, or scored NaN, which serde_json cannot read back.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(untagged)]
enum Solved {
    Scored {
        crf: f64,
        jod: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        measured: Option<f64>,
    },
    Crf(f64),
}

/// Per-chunk solved CRF cache for target quality, so a resume skips re-probing.
pub struct CrfCache {
    pub path: PathBuf,
    state: Mutex<HashMap<String, Solved>>,
}

impl CrfCache {
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let state = load_json_or_default(path, "tq.json")?;
        Ok(Self {
            path: path.to_owned(),
            state: Mutex::new(state),
        })
    }

    pub fn get(&self, chunk_key: &str) -> Option<f64> {
        self.state.lock().unwrap().get(chunk_key).map(|s| match *s {
            Solved::Scored { crf, .. } | Solved::Crf(crf) => crf,
        })
    }

    /// Of the finished chunk where that was measured, else of the probe.
    pub fn jod(&self, chunk_key: &str) -> Option<f64> {
        match self.state.lock().unwrap().get(chunk_key) {
            Some(Solved::Scored { jod, measured, .. }) => Some(measured.unwrap_or(*jod)),
            _ => None,
        }
    }

    pub fn probed(&self, chunk_key: &str) -> Option<f64> {
        match self.state.lock().unwrap().get(chunk_key) {
            Some(Solved::Scored { jod, .. }) => Some(*jod),
            _ => None,
        }
    }

    pub fn unmeasured(&self, chunk_key: &str) -> bool {
        matches!(
            self.state.lock().unwrap().get(chunk_key),
            Some(Solved::Scored { measured: None, .. })
        )
    }

    pub fn insert(&self, chunk_key: &str, crf: f64, jod: f64) -> Result<()> {
        let solved = if jod.is_finite() {
            Solved::Scored {
                crf,
                jod,
                measured: None,
            }
        } else {
            Solved::Crf(crf)
        };
        let mut state = self.state.lock().unwrap();
        state.insert(chunk_key.to_owned(), solved);
        write_json_atomic(&self.path, &*state)
    }

    pub fn set_measured(&self, chunk_key: &str, jod: f64) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        if let Some(Solved::Scored { measured, .. }) = state.get_mut(chunk_key) {
            *measured = Some(jod);
        }
        write_json_atomic(&self.path, &*state)
    }
}

const FNV_OFFSET: u64 = 0xcbf29ce484222325;

fn fnv1a(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// FNV-1a, because `DefaultHasher` is free to change between Rust releases.
pub fn stable_hash(text: &str) -> u64 {
    fnv1a(FNV_OFFSET, text.as_bytes())
}

/// `.avet_<stem>`, shortened with a hash of the stem where that passes the 255-byte name limit.
fn temp_dir_name(stem: &str) -> String {
    let name = format!(".avet_{stem}");
    if name.len() <= crate::scanner::NAME_MAX {
        return name;
    }
    crate::scanner::fit_name(&name, &format!("-{:016x}", stable_hash(stem)))
}

pub struct TempDir {
    pub path: PathBuf,
    pub index_path: PathBuf,
    pub scenes_path: PathBuf,
    pub done_path: PathBuf,
    pub tq_path: PathBuf,
    pub fingerprint_path: PathBuf,
    pub source_id_path: PathBuf,
    pub failed_path: PathBuf,
    pub failed_profile_path: PathBuf,
    pub delivered_path: PathBuf,
    pub attempts_path: PathBuf,
    pub chunks_dir: PathBuf,
    pub crop_cache: PathBuf,
    pub interlace_cache: PathBuf,
    pub tracks_path: PathBuf,
    pub remux_path: PathBuf,
    pub video_path: PathBuf,
    pub mux_path: PathBuf,
    pub timestamps_path: PathBuf,
    pub hdr10plus_path: PathBuf,
    pub captions_path: PathBuf,
}

impl TempDir {
    pub fn for_video(output_dir: &Path, video_stem: &str) -> Self {
        let path = output_dir.join(temp_dir_name(video_stem));
        remove_symlink(&path);
        let index_path = path.join("frame-index.ffindex");
        let scenes_path = path.join("scenes.json");
        let done_path = path.join("done.json");
        let tq_path = path.join("tq.json");
        let fingerprint_path = path.join("profile.fingerprint");
        let source_id_path = path.join("source.path");
        let failed_path = path.join(".failed");
        let failed_profile_path = path.join("failed.profile");
        let delivered_path = path.join("delivered");
        let attempts_path = path.join("attempts");
        let chunks_dir = path.join("chunks");
        let crop_cache = path.join("crop.cache");
        let interlace_cache = path.join("interlace.cache");
        let tracks_path = path.join("tracks.mkv");
        let remux_path = path.join("source.mkv");
        let video_path = path.join("video.ivf");
        let mux_path = path.join("muxed.mkv");
        let timestamps_path = path.join("timestamps.txt");
        let hdr10plus_path = path.join("hdr10plus.json");
        let captions_path = path.join("captions.srt");
        Self {
            path,
            index_path,
            scenes_path,
            done_path,
            tq_path,
            fingerprint_path,
            source_id_path,
            failed_path,
            failed_profile_path,
            delivered_path,
            attempts_path,
            chunks_dir,
            crop_cache,
            interlace_cache,
            tracks_path,
            remux_path,
            video_path,
            mux_path,
            timestamps_path,
            hdr10plus_path,
            captions_path,
        }
    }

    fn refuse_symlink(&self) -> Result<()> {
        anyhow::ensure!(
            !self.path.is_symlink(),
            "{} is a symbolic link",
            self.path.display()
        );
        Ok(())
    }

    pub fn create_dirs(&self) -> Result<()> {
        self.refuse_symlink()?;
        std::fs::create_dir_all(&self.chunks_dir)
            .with_context(|| format!("create {}", self.chunks_dir.display()))
    }

    pub fn chunk_path(&self, key: &str) -> PathBuf {
        self.chunks_dir.join(format!("{key}.ivf"))
    }

    pub fn remove_unfinished_chunks(&self) {
        if self.chunks_dir.is_symlink() {
            return;
        }
        let done: DoneState =
            load_json_or_default(&self.done_path, "done.json").unwrap_or_default();
        let Ok(entries) = std::fs::read_dir(&self.chunks_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let finished = path
                .file_stem()
                .and_then(|key| done.chunks.get(key.to_str()?))
                .is_some_and(|info| entry.metadata().is_ok_and(|m| m.len() == info.size_bytes));
            if !finished {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    fn record(&self) -> Option<String> {
        std::fs::read_to_string(&self.source_id_path)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    pub fn recorded_id(&self) -> Option<String> {
        let recorded = self.record()?;
        Some(upgraded_id(&recorded).unwrap_or(recorded))
    }

    /// A different source with the same stem wipes the dir; it describes the old video.
    pub fn claim_source(&self, source: &Path, stem: &str) -> Result<()> {
        self.refuse_symlink()?;
        let (id, read) = match source_id(source) {
            Ok(id) => (id, true),
            Err(_) => (path_and_size(source)?.0, false),
        };
        let recorded = self.record();
        let same = recorded.as_ref().is_some_and(|prev| same_source(prev, &id));
        if recorded.is_some() && !same {
            tracing::warn!("[{stem}] temp dir belongs to a different source - discarding it");
            // The record goes last: cut off before that, the next start discards the rest.
            self.clear_work()?;
            std::fs::remove_dir_all(&self.path)
                .with_context(|| format!("remove stale temp dir: {}", self.path.display()))?;
        }
        if self.path.is_dir() {
            remove_symlinks_in(&self.path)?;
        }
        self.create_dirs()?;
        remove_symlinks_in(&self.chunks_dir)?;
        if same && (!read || recorded.as_ref() == Some(&id)) && self.source_id_path.exists() {
            return Ok(());
        }
        write_atomic(&self.source_id_path, id.as_bytes())
    }

    pub fn source_unchanged(&self, source: &Path) -> bool {
        let Some(recorded) = self.record() else {
            return false;
        };
        match source_id(source) {
            Ok(now) => same_source(&recorded, &now),
            Err(_) => path_and_size(source).is_ok_and(|(now, _)| now == without_hash(&recorded)),
        }
    }

    pub fn source_replaced(&self, source: &Path) -> bool {
        let Some(recorded) = self.record() else {
            return false;
        };
        scanned_id(source).is_some_and(|id| !same_source(&recorded, &id))
    }

    /// A marker is a verdict on the source under one encode.toml; a marker without a record stays.
    pub fn failed_under_another_profile(&self, encode_toml: &Path) -> bool {
        let then = std::fs::read_to_string(&self.failed_profile_path).ok();
        match (then, profile_id(encode_toml)) {
            (Some(then), Some(now)) => then.trim() != now,
            _ => false,
        }
    }

    pub fn clear_failed(&self) {
        let _ = std::fs::remove_file(&self.failed_path);
        let _ = std::fs::remove_file(&self.failed_profile_path);
    }

    /// The output of this very source is in place and the source not yet archived.
    pub fn awaits_archiving(&self, source: &Path) -> bool {
        if self.path.is_symlink() || !self.delivered_path.exists() {
            return false;
        }
        let (Some(recorded), Ok(now)) = (self.record(), source_id(source)) else {
            return false;
        };
        if !same_source(&recorded, &now) {
            return false;
        }
        if recorded != now {
            let _ = write_atomic(&self.source_id_path, now.as_bytes());
        }
        true
    }

    pub fn mark_delivered(&self, keep_temp: bool) -> Result<()> {
        write_atomic(&self.delivered_path, if keep_temp { b"keep" } else { b"" })
    }

    /// From here on the temp dir only says that the source still has to be archived.
    pub fn clear_work(&self) -> Result<()> {
        self.refuse_symlink()?;
        for entry in std::fs::read_dir(&self.path)
            .with_context(|| format!("read {}", self.path.display()))?
        {
            let entry = entry.with_context(|| format!("read {}", self.path.display()))?;
            let path = entry.path();
            if path == self.delivered_path || path == self.source_id_path {
                continue;
            }
            let removed = if entry.file_type().is_ok_and(|t| t.is_dir()) {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            removed.with_context(|| format!("remove {}", path.display()))?;
        }
        Ok(())
    }

    pub fn finish_delivery(&self) -> Result<()> {
        self.refuse_symlink()?;
        if std::fs::read(&self.delivered_path).is_ok_and(|kept| kept == b"keep") {
            return std::fs::remove_file(&self.delivered_path)
                .with_context(|| format!("remove {}", self.delivered_path.display()));
        }
        std::fs::remove_dir_all(&self.path)
            .with_context(|| format!("remove {}", self.path.display()))
    }
}

pub fn remove_orphans(input_dir: &Path, output_dir: &Path) {
    let mut dirs = Vec::new();
    find_job_dirs(output_dir, &mut dirs);
    for dir in dirs {
        let Some(source) = recorded_source(&dir) else {
            continue;
        };
        let profile = source
            .strip_prefix(input_dir)
            .ok()
            .and_then(|rel| rel.components().next());
        // A share's mount point reads as an empty folder while the share isn't mounted.
        if !profile.is_some_and(|p| input_dir.join(p).join("encode.toml").is_file()) {
            continue;
        }
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let output = dir.with_file_name(format!("{stem}.mkv"));
        let gone = |path: &Path| {
            path.symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        };
        if !gone(&source) || !gone(&output) {
            continue;
        }
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => tracing::info!(
                "[{stem}] removed {}: its source {} is gone",
                dir.display(),
                source.display()
            ),
            Err(e) => crate::scanner::report(format!("could not remove {}: {e}", dir.display())),
        }
    }
}

fn find_job_dirs(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".avet_") {
            found.push(entry.path());
        } else if !name.starts_with('.') {
            find_job_dirs(&entry.path(), found);
        }
    }
}

fn recorded_source(dir: &Path) -> Option<PathBuf> {
    let record = std::fs::read_to_string(dir.join("source.path")).ok()?;
    let (path, size) = without_hash(record.trim_end()).rsplit_once('\n')?;
    (!size.is_empty() && size.bytes().all(|b| b.is_ascii_digit())).then(|| PathBuf::from(path))
}

pub fn profile_id(encode_toml: &Path) -> Option<String> {
    let raw = std::fs::read(encode_toml).ok()?;
    Some(format!(
        "{:016x}",
        stable_hash(&String::from_utf8_lossy(&raw))
    ))
}

const ID_SAMPLE: u64 = 1 << 20;
const HASH_PREFIX: &str = "fnv1a:";

fn path_and_size(source: &Path) -> Result<(String, u64)> {
    let size = std::fs::metadata(source)
        .with_context(|| format!("read the size of {}", source.display()))?
        .len();
    Ok((format!("{}\n{size}", source.display()), size))
}

fn content_hash(source: &Path, size: u64) -> std::io::Result<u64> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = std::fs::File::open(source)?;
    let mut sample = Vec::new();
    (&mut file).take(ID_SAMPLE).read_to_end(&mut sample)?;
    let hash = fnv1a(FNV_OFFSET, &sample);
    if size <= ID_SAMPLE {
        return Ok(hash);
    }
    file.seek(SeekFrom::Start((size - ID_SAMPLE).max(ID_SAMPLE)))?;
    sample.clear();
    file.take(ID_SAMPLE).read_to_end(&mut sample)?;
    Ok(fnv1a(hash, &sample))
}

/// Not the mtime: a copy that only touched it would throw away hours of encoding.
pub fn source_id(source: &Path) -> Result<String> {
    let (id, size) = path_and_size(source)?;
    let hash = content_hash(source, size).with_context(|| format!("read {}", source.display()))?;
    Ok(format!("{id}\n{HASH_PREFIX}{hash:016x}"))
}

static SCANNED: Mutex<BTreeMap<PathBuf, (u64, SystemTime, String)>> = Mutex::new(BTreeMap::new());

fn scanned_id(source: &Path) -> Option<String> {
    let meta = std::fs::metadata(source).ok()?;
    let (size, modified) = (meta.len(), meta.modified().ok()?);
    let mut scanned = SCANNED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((s, m, id)) = scanned.get(source)
        && (*s, *m) == (size, modified)
    {
        return Some(id.clone());
    }
    let id = source_id(source).ok()?;
    scanned.insert(source.to_path_buf(), (size, modified, id.clone()));
    Some(id)
}

fn without_hash(id: &str) -> &str {
    id.rsplit_once('\n')
        .filter(|(_, last)| last.starts_with(HASH_PREFIX))
        .map_or(id, |(rest, _)| rest)
}

/// A record from before the hash, or an id of a source that cannot be read, holds only path and size.
fn same_source(recorded: &str, id: &str) -> bool {
    recorded == id || recorded == without_hash(id) || without_hash(recorded) == id
}

fn upgraded_id(recorded: &str) -> Option<String> {
    let (path, size) = recorded.rsplit_once('\n')?;
    if size.is_empty() || !size.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    source_id(Path::new(path))
        .ok()
        .filter(|now| same_source(recorded, now))
}

fn remove_symlink(path: &Path) {
    if !path.is_symlink() {
        return;
    }
    match std::fs::remove_file(path) {
        Ok(()) => tracing::warn!(
            "{} was a symbolic link - removed the link, its target is untouched",
            path.display()
        ),
        Err(e) => crate::scanner::report(format!(
            "could not remove the symbolic link {}: {e}",
            path.display()
        )),
    }
}

fn remove_symlinks_in(dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry
            .with_context(|| format!("read {}", dir.display()))?
            .path();
        remove_symlink(&path);
        anyhow::ensure!(!path.is_symlink(), "{} is a symbolic link", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
