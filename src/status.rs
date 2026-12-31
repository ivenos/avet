use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::av1::IvfFrames;
use crate::job::JobContext;
use crate::scanner::{Job, Scan};

const PROGRESS_EVERY: Duration = Duration::from_secs(300);
const QUEUE_SHOWN: usize = 20;
const ATTENTION_SHOWN: usize = 20;
const DONE_KEPT: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub version: String,
    pub input: String,
    pub job: Option<JobView>,
    pub queued: usize,
    pub queue: Vec<Queued>,
    pub attention_total: usize,
    pub attention: Vec<Attention>,
    pub done: Vec<Finished>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobView {
    pub name: String,
    pub source: String,
    pub source_bytes: u64,
    pub output: String,
    pub steps: Vec<String>,
    pub step: usize,
    pub chunks_done: usize,
    pub chunks: usize,
    pub frames_done: u64,
    pub frames: u64,
    pub fps: f64,
    pub bytes: u64,
    pub left_secs: Option<u64>,
    pub activity: String,
    pub workers: Vec<WorkerView>,
    pub warning: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkerView {
    pub chunk: usize,
    pub frames_done: u64,
    pub frames: u64,
    pub phase: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Queued {
    pub name: String,
    pub profile: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Finished {
    pub name: String,
    pub source_bytes: u64,
    pub output_bytes: u64,
    pub secs: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Trouble {
    Refused,
    Retrying,
    Failed,
    #[default]
    Skipped,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attention {
    pub name: String,
    pub trouble: Trouble,
    pub reason: String,
}

pub struct Resumed {
    pub chunks: usize,
    pub frames: u64,
    pub bytes: u64,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Step {
    Prepare,
    Encode,
    Audio,
    Mux,
    Check,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Step::Prepare => "prepare",
            Step::Encode => "encode",
            Step::Audio => "audio",
            Step::Mux => "mux",
            Step::Check => "check",
        }
    }
}

struct State {
    version: String,
    input: String,
    queue: Vec<(PathBuf, Queued)>,
    scanned: Option<Instant>,
    attention: Vec<(PathBuf, Attention)>,
    done: Vec<(PathBuf, Finished)>,
    job: Option<Running>,
}

struct Running {
    source: PathBuf,
    stem: String,
    view: JobView,
    encode: Option<Encode>,
}

struct Encode {
    started: Instant,
    ended: Option<Instant>,
    logged: Instant,
    resumed_frames: u64,
    frames: u64,
    bytes: u64,
    workers: Vec<Worker>,
}

#[derive(Default)]
struct Worker {
    view: WorkerView,
    file: Option<(u64, PathBuf)>,
    is_chunk: bool,
    bytes: u64,
}

static STATE: Mutex<State> = Mutex::new(State {
    version: String::new(),
    input: String::new(),
    queue: Vec::new(),
    scanned: None,
    attention: Vec::new(),
    done: Vec::new(),
    job: None,
});

static FILES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static WORKER: Cell<Option<usize>> = const { Cell::new(None) };
}

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

fn queue_entries<'a>(jobs: impl IntoIterator<Item = &'a Job>) -> Vec<(PathBuf, Queued)> {
    jobs.into_iter()
        .filter(|job| !crate::job::RETRIES.refused(job))
        .map(|job| {
            let queued = Queued {
                name: file_name(&job.source_file),
                profile: job.profile_name(),
                bytes: file_size(&job.source_file),
            };
            (job.source_file.clone(), queued)
        })
        .collect()
}

impl State {
    fn begin(&mut self, source: &Path, stem: &str, source_bytes: u64) {
        self.queue.retain(|(path, _)| path != source);
        let steps = [
            Step::Prepare,
            Step::Encode,
            Step::Audio,
            Step::Mux,
            Step::Check,
        ];
        self.job = Some(Running {
            source: source.to_owned(),
            stem: stem.to_owned(),
            view: JobView {
                name: file_name(source),
                source_bytes,
                steps: steps.map(|s| s.name().to_owned()).to_vec(),
                activity: "starting".into(),
                ..JobView::default()
            },
            encode: None,
        });
    }

    fn activity(&mut self, text: &str) -> String {
        match &mut self.job {
            Some(job) => std::mem::replace(&mut job.view.activity, text.to_owned()),
            None => String::new(),
        }
    }

    fn step(&mut self, step: Step, now: Instant) {
        let Some(job) = &mut self.job else { return };
        if let Some(i) = job.view.steps.iter().position(|s| s == step.name()) {
            job.view.step = i;
        }
        job.view.activity.clear();
        if let Some(encode) = &mut job.encode
            && step != Step::Encode
        {
            encode.ended.get_or_insert(now);
        }
    }

    fn encoding(
        &mut self,
        chunks: usize,
        frames: u64,
        resumed: Resumed,
        workers: usize,
        now: Instant,
    ) {
        let Some(job) = &mut self.job else { return };
        job.view.chunks = chunks;
        job.view.frames = frames;
        job.view.chunks_done = resumed.chunks;
        job.encode = Some(Encode {
            started: now,
            ended: None,
            logged: now,
            resumed_frames: resumed.frames,
            frames: resumed.frames,
            bytes: resumed.bytes,
            workers: (0..workers).map(|_| Worker::default()).collect(),
        });
        self.step(Step::Encode, now);
    }

    fn worker(&mut self, id: Option<usize>) -> Option<&mut Worker> {
        self.job.as_mut()?.encode.as_mut()?.workers.get_mut(id?)
    }

    fn chunk_done(&mut self, id: Option<usize>, frames: u64, bytes: u64) {
        if let Some(worker) = self.worker(id) {
            *worker = Worker::default();
        }
        let Some(job) = &mut self.job else { return };
        if let Some(encode) = &mut job.encode {
            job.view.chunks_done += 1;
            encode.frames += frames;
            encode.bytes += bytes;
        }
    }

    fn finish(&mut self, finished: impl FnOnce(String) -> Finished) {
        let Some(job) = &self.job else { return };
        let (source, entry) = (job.source.clone(), finished(job.view.name.clone()));
        self.done.retain(|(path, _)| *path != source);
        self.done.push((source, entry));
        let extra = self.done.len().saturating_sub(DONE_KEPT);
        self.done.drain(..extra);
    }

    fn warning(&mut self, message: &str) {
        let Some(job) = &mut self.job else { return };
        let line = message.lines().next().unwrap_or_default();
        let line = line
            .strip_prefix(&format!("[{}] ", job.stem))
            .unwrap_or(line);
        job.view.warning = line.to_owned();
    }

    fn requeue(&mut self, scanned: Vec<(PathBuf, Queued)>, now: Instant) {
        let running = self.job.as_ref().map(|job| &job.source);
        self.queue = scanned
            .into_iter()
            .filter(|(path, _)| Some(path) != running)
            .collect();
        self.scanned = Some(now);
    }

    fn unreadable(&mut self, input_dir: &Path, error: &anyhow::Error, now: Instant) {
        let entry = Attention {
            name: input_dir.display().to_string(),
            trouble: Trouble::Retrying,
            reason: format!("{error:#}"),
        };
        self.attention = vec![(input_dir.to_owned(), entry)];
        self.scanned = Some(now);
    }

    fn job_view(&self, now: Instant) -> Option<JobView> {
        let job = self.job.as_ref()?;
        let mut view = job.view.clone();
        let Some(encode) = &job.encode else {
            return Some(view);
        };
        let running = || encode.workers.iter().filter(|w| w.is_chunk);
        view.frames_done = encode.frames
            + running()
                .map(|w| w.view.frames_done.min(w.view.frames))
                .sum::<u64>();
        view.bytes = encode.bytes + running().map(|w| w.bytes).sum::<u64>();
        let secs = encode
            .ended
            .unwrap_or(now)
            .duration_since(encode.started)
            .as_secs_f64();
        let encoded = view.frames_done.saturating_sub(encode.resumed_frames);
        if encoded > 0 && secs > 0.0 {
            view.fps = encoded as f64 / secs;
            let left = view.frames.saturating_sub(view.frames_done);
            view.left_secs =
                (left > 0).then(|| (left as f64 * secs / encoded as f64).round() as u64);
        }
        if encode.ended.is_none() {
            view.workers = encode.workers.iter().map(|w| w.view.clone()).collect();
        }
        Some(view)
    }

    fn snapshot(&self, now: Instant) -> Snapshot {
        let running = self.job.as_ref().map(|job| &job.source);
        let attention = || {
            let others = self.attention.iter();
            others.filter(|(path, _)| Some(path) != running)
        };
        Snapshot {
            version: self.version.clone(),
            input: self.input.clone(),
            job: self.job_view(now),
            queued: self.queue.len(),
            queue: self
                .queue
                .iter()
                .take(QUEUE_SHOWN)
                .map(|(_, queued)| queued.clone())
                .collect(),
            attention_total: attention().count(),
            attention: attention()
                .take(ATTENTION_SHOWN)
                .map(|(_, entry)| entry.clone())
                .collect(),
            done: self.done.iter().map(|(_, done)| done.clone()).collect(),
        }
    }

    fn progress_line(&mut self, now: Instant) -> Option<String> {
        let encode = self.job.as_mut()?.encode.as_mut()?;
        if encode.ended.is_some() || now.duration_since(encode.logged) < PROGRESS_EVERY {
            return None;
        }
        encode.logged = now;
        let view = self.job_view(now)?;
        let left = view.left_secs.map_or_else(String::new, |secs| {
            format!(" - {} left", crate::job::format_duration(secs))
        });
        Some(format!(
            "[{}] {}% - chunk {}/{} - {:.1} fps - {}{left}",
            self.job.as_ref()?.stem,
            view.frames_done * 100 / view.frames.max(1),
            view.chunks_done,
            view.chunks,
            view.fps,
            crate::job::format_size(view.bytes)
        ))
    }

    fn encoder_files(&self) -> Vec<(usize, u64, PathBuf)> {
        let workers = self.job.as_ref().and_then(|job| job.encode.as_ref());
        workers
            .into_iter()
            .flat_map(|encode| encode.workers.iter().enumerate())
            .filter_map(|(id, worker)| {
                let (file, path) = worker.file.as_ref()?;
                Some((id, *file, path.clone()))
            })
            .collect()
    }

    fn encoder_wrote(&mut self, id: usize, file: u64, frames: u64, bytes: u64) {
        if let Some(worker) = self.worker(Some(id))
            && worker.file.as_ref().is_some_and(|(f, _)| *f == file)
        {
            worker.view.frames_done = frames;
            worker.bytes = bytes;
        }
    }
}

pub fn queued(jobs: &[Job]) {
    let entries = queue_entries(jobs);
    let mut state = state();
    state.queue = entries;
    state.scanned = Some(Instant::now());
}

fn troubles(scan: &Scan, input_dir: &Path) -> Vec<(PathBuf, Attention)> {
    let mut found = crate::job::RETRIES.troubles(&scan.jobs, input_dir);
    let mut skipped = scan.skipped.clone();
    skipped.sort_by_key(|(_, entry)| entry.trouble != Trouble::Failed);
    found.extend(skipped);
    found
}

pub fn attention(scan: &Scan, input_dir: &Path) {
    let found = troubles(scan, input_dir);
    let mut state = state();
    state.attention = found;
    state.scanned = Some(Instant::now());
}

pub fn unreadable(input_dir: &Path, error: &anyhow::Error) {
    state().unreadable(input_dir, error, Instant::now());
}

pub fn begin(job: &Job) {
    let bytes = file_size(&job.source_file);
    state().begin(&job.source_file, job.stem(), bytes);
}

pub fn end() {
    state().job = None;
}

pub fn source_size(source: &Path) {
    let bytes = file_size(source);
    if let Some(job) = &mut state().job {
        job.view.source_bytes = bytes;
    }
}

pub fn describe(source: String, output: String) {
    if let Some(job) = &mut state().job {
        job.view.source = source;
        job.view.output = output;
    }
}

pub fn activity(text: &str) {
    state().activity(text);
}

pub struct Doing(String);

pub fn doing(text: &str) -> Doing {
    Doing(state().activity(text))
}

impl Drop for Doing {
    fn drop(&mut self) {
        state().activity(&self.0);
    }
}

pub fn copying() {
    if let Some(job) = &mut state().job {
        job.view.steps.retain(|s| s != Step::Encode.name());
    }
}

pub fn step(step: Step) {
    state().step(step, Instant::now());
}

pub fn encoding(chunks: usize, frames: u64, resumed: Resumed, workers: usize) {
    state().encoding(chunks, frames, resumed, workers, Instant::now());
}

pub fn worker(id: usize) {
    WORKER.set(Some(id));
}

pub fn chunk(number: usize, frames: u64) {
    if let Some(worker) = state().worker(WORKER.get()) {
        *worker = Worker::default();
        worker.view.chunk = number;
        worker.view.frames = frames;
    }
}

pub fn phase(phase: &str, detail: String) {
    if let Some(worker) = state().worker(WORKER.get()) {
        worker.view.phase = phase.to_owned();
        worker.view.detail = detail;
    }
}

pub fn encoder_writes(file: &Path, is_chunk: bool) {
    if let Some(worker) = state().worker(WORKER.get()) {
        worker.file = Some((FILES.fetch_add(1, Ordering::Relaxed), file.to_owned()));
        worker.is_chunk = is_chunk;
        worker.view.frames_done = 0;
        worker.bytes = 0;
    }
}

pub fn chunk_done(frames: u64, bytes: u64) {
    state().chunk_done(WORKER.get(), frames, bytes);
}

pub fn idle() {
    if let Some(worker) = state().worker(WORKER.get()) {
        *worker = Worker::default();
    }
}

pub fn finished(source_bytes: u64, output_bytes: u64, secs: u64) {
    state().finish(|name| Finished {
        name,
        source_bytes,
        output_bytes,
        secs,
    });
}

pub fn failed() {
    if let Some(job) = &mut state().job {
        job.encode = None;
        job.view.chunks = 0;
    }
}

pub struct Warnings;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == crate::job::BESIDE_JOB {
            return;
        }
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        state().warning(&message.0);
    }
}

struct Output {
    file: Option<PathBuf>,
    stopped: bool,
}

static OUTPUT: Mutex<Output> = Mutex::new(Output {
    file: None,
    stopped: false,
});

fn output() -> MutexGuard<'static, Output> {
    OUTPUT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// In the temp dir, not in the output folder, which can be a network share.
fn snapshot_dir() -> PathBuf {
    std::env::temp_dir().join(format!("avet-{}", unsafe { libc::getuid() }))
}

fn snapshot_path(output_dir: &Path) -> Result<PathBuf> {
    let output = output_dir
        .canonicalize()
        .with_context(|| format!("resolve {}", output_dir.display()))?;
    let key = crate::resume::stable_hash(&output.to_string_lossy());
    Ok(snapshot_dir().join(format!("status-{key:016x}.json")))
}

/// Anyone can take a name in a shared temp dir first.
fn create_private(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(e).with_context(|| format!("create {}", dir.display()));
        }
        _ => {}
    }
    let meta = std::fs::symlink_metadata(dir).with_context(|| format!("read {}", dir.display()))?;
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::getuid() } && meta.mode() & 0o077 == 0,
        "{} is not a folder of this user alone",
        dir.display()
    );
    Ok(())
}

fn write_snapshot(path: &Path, snapshot: &Snapshot) -> Result<()> {
    let scratch = path.with_extension("json.part");
    std::fs::write(&scratch, serde_json::to_vec(snapshot)?)
        .with_context(|| format!("write {}", scratch.display()))?;
    std::fs::rename(&scratch, path)
        .with_context(|| format!("rename {} to {}", scratch.display(), path.display()))
}

#[derive(Default)]
struct Written(Option<Snapshot>);

impl Written {
    fn update(&mut self, path: &Path, snapshot: &Snapshot) -> Result<bool> {
        if self.0.as_ref() == Some(snapshot) && path.exists() {
            return Ok(false);
        }
        if let Some(dir) = path.parent() {
            create_private(dir)?;
        }
        write_snapshot(path, snapshot)?;
        self.0 = Some(snapshot.clone());
        Ok(true)
    }
}

fn read_snapshot(path: &Path) -> Option<Snapshot> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// A share without locks refuses flock, and avet then runs without its lock.
fn runs(lock: &Path, snapshot: &Path) -> bool {
    let Ok(file) = std::fs::File::open(lock) else {
        return false;
    };
    match file.try_lock_shared() {
        Ok(()) => false,
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(std::fs::TryLockError::Error(_)) => snapshot.exists(),
    }
}

pub struct Stop;

impl Drop for Stop {
    fn drop(&mut self) {
        stop();
    }
}

pub fn stop() {
    let mut output = output();
    output.stopped = true;
    if let Some(file) = output.file.take() {
        let _ = std::fs::remove_file(file);
    }
    crate::terminal::close();
}

pub fn start(input_dir: &Path, output_dir: &Path, poll: Duration, view: bool) -> Stop {
    {
        let mut state = state();
        state.version = crate::VERSION.to_owned();
        state.input = input_dir.display().to_string();
    }
    let file = snapshot_path(output_dir).and_then(|file| {
        create_private(&snapshot_dir())?;
        Ok(file)
    });
    match file {
        Ok(file) => output().file = Some(file),
        Err(e) => tracing::warn!("avet status has nothing to show: {e:#}"),
    }
    if view {
        crate::terminal::open();
    }
    std::thread::spawn(publish);
    let ctx = JobContext {
        input_dir: input_dir.to_owned(),
        output_dir: output_dir.to_owned(),
        poll,
    };
    std::thread::spawn(move || read_files(&ctx));
    Stop
}

fn publish() {
    let mut warned = false;
    let mut written = Written::default();
    loop {
        let now = Instant::now();
        let (snapshot, line) = {
            let mut state = state();
            (state.snapshot(now), state.progress_line(now))
        };
        if let Some(line) = line {
            tracing::info!("{line}");
        }
        let result = {
            let output = output();
            if output.stopped {
                return;
            }
            output
                .file
                .as_ref()
                .map_or(Ok(false), |file| written.update(file, &snapshot))
        };
        if let Err(e) = result
            && !warned
        {
            warned = true;
            tracing::warn!("avet status has nothing to show: {e:#}");
        }
        crate::terminal::draw(&snapshot);
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// A read from a share that stopped answering blocks, so `publish` runs apart from these.
fn read_files(ctx: &JobContext) {
    let mut counters: HashMap<usize, (u64, IvfFrames, u64)> = HashMap::new();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let files = state().encoder_files();
        for (id, file, path) in files {
            let counter = counters.entry(id).or_default();
            if counter.0 != file {
                *counter = (file, IvfFrames::default(), 0);
            }
            counter.2 = counter.1.read(&path).unwrap_or(counter.2);
            let bytes = file_size(&path);
            state().encoder_wrote(id, file, counter.2, bytes);
        }
        let (due, before) = {
            let state = state();
            let due =
                state.job.is_some() && state.scanned.is_none_or(|at| at.elapsed() >= ctx.poll);
            (due, state.scanned)
        };
        if due {
            let found = crate::scanner::scan_quietly(&ctx.input_dir, &ctx.output_dir).map(|scan| {
                crate::job::check_profiles(&scan.jobs, ctx);
                let attention = troubles(&scan, &ctx.input_dir);
                let queue = queue_entries(&crate::job::RETRIES.in_turn(scan.jobs));
                (attention, queue)
            });
            let mut state = state();
            if state.scanned != before {
                continue;
            }
            match found {
                Ok((attention, queue)) => {
                    state.attention = attention;
                    state.requeue(queue, Instant::now());
                }
                Err(e) => state.unreadable(&ctx.input_dir, &e, Instant::now()),
            }
        }
    }
}

pub fn show(output_dir: &Path) -> Result<()> {
    use std::io::Write;

    let file = snapshot_path(output_dir).ok();
    let lock = output_dir.join(".avet.lock");
    let read = || {
        let file = file.as_deref()?;
        runs(&lock, file).then(|| read_snapshot(file)).flatten()
    };
    let running = match read() {
        Some(first) if crate::color_terminal() => crate::terminal::watch(first, read),
        Some(first) => {
            let mut out = std::io::stdout().lock();
            for line in crate::view::render(&first, crate::view::MAX_WIDTH, usize::MAX, false) {
                let _ = writeln!(out, "{line}");
            }
            true
        }
        None => false,
    };
    let held = || {
        std::fs::File::open(&lock).is_ok_and(|file| {
            matches!(
                file.try_lock_shared(),
                Err(std::fs::TryLockError::WouldBlock)
            )
        })
    };
    anyhow::ensure!(
        running || !held(),
        "avet runs for {}, but its state is not in {}: run avet status as the same user and with the same temp folder",
        output_dir.display(),
        snapshot_dir().display()
    );
    anyhow::ensure!(running, "no avet is running for {}", output_dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        State {
            version: "1.2.0".into(),
            input: "/input".into(),
            queue: Vec::new(),
            scanned: None,
            attention: Vec::new(),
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

    fn trouble(path: &str, trouble: Trouble) -> (PathBuf, Attention) {
        let entry = Attention {
            name: file_name(Path::new(path)),
            trouble,
            reason: "no GPU".into(),
        };
        (path.into(), entry)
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
            secs: 7,
            ..Finished::default()
        });
        state.attention = vec![trouble("/input/movies/no-gpu.mkv", Trouble::Retrying)];
        let snapshot = state.snapshot(start + Duration::from_secs(10));
        let job = snapshot.job.as_ref().unwrap();
        assert_eq!(job.name, "film.mkv");
        assert_eq!(job.warning, "chunk 00002 floor unreachable, using crf 20");
        assert_eq!((job.steps.len(), job.step), (5, 1));
        assert_eq!(snapshot.done[0].secs, 7);
        assert_eq!(snapshot.attention[0].trouble, Trouble::Retrying);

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

        state.encoding(4, 400, resumed(1, 100, 1_000_000), 2, start);
        assert_eq!(state.progress_line(at(299)), None);
        state.chunk_done(None, 100, 2_000_000);
        assert_eq!(
            state.progress_line(at(300)).as_deref(),
            Some("[film] 50% - chunk 2/4 - 0.3 fps - 3.0 MB - 10m00s left")
        );
        assert_eq!(state.progress_line(at(301)), None);
        assert_eq!(state.progress_line(at(599)), None);
        state.chunk_done(None, 100, 1_000_000);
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
    fn a_started_job_leaves_the_queue_and_a_rescan_puts_new_files_where_they_run() {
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
        assert_eq!(names(&state), ["aa.mkv", "c.mkv", "b.mkv"]);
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
    fn a_file_encoded_again_keeps_one_line_and_old_results_make_room() {
        let mut state = state();
        let done = |state: &mut State, secs: u64| {
            state.finish(|name| Finished {
                name,
                secs,
                ..Finished::default()
            })
        };
        done(&mut state, 1);
        assert!(state.done.is_empty(), "no job is running");

        for (name, secs) in [("a", 1), ("b", 2), ("a", 3)] {
            state.begin(Path::new(&format!("/in/p/{name}.mkv")), name, 1);
            done(&mut state, secs);
        }
        let shown = state.snapshot(Instant::now()).done;
        assert_eq!(shown.len(), 2);
        assert_eq!((shown[1].name.as_str(), shown[1].secs), ("a.mkv", 3));

        for n in 0..DONE_KEPT + 5 {
            state.begin(Path::new(&format!("/in/p/{n}.mkv")), "n", 1);
            done(&mut state, 1);
        }
        let shown = state.snapshot(Instant::now()).done;
        assert_eq!(shown.len(), DONE_KEPT);
        assert_eq!(shown[DONE_KEPT - 1].name, format!("{}.mkv", DONE_KEPT + 4));
    }

    #[test]
    fn what_needs_attention_is_counted_in_full_and_leaves_out_the_running_video() {
        let mut state = state();
        state.attention = (0..ATTENTION_SHOWN + 5)
            .map(|n| trouble(&format!("/input/p/{n}.mkv"), Trouble::Retrying))
            .collect();
        state.begin(Path::new("/input/p/0.mkv"), "0", 1);
        let snapshot = state.snapshot(Instant::now());
        assert_eq!(snapshot.attention_total, ATTENTION_SHOWN + 4);
        assert_eq!(snapshot.attention.len(), ATTENTION_SHOWN);
        assert_eq!(snapshot.attention[0].name, "1.mkv");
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
}
