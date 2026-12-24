use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::av1::IvfFrames;
use crate::scanner::Job;

const PROGRESS_EVERY: Duration = Duration::from_secs(300);
const QUEUE_SHOWN: usize = 20;
const DONE_KEPT: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub version: String,
    pub input: String,
    pub job: Option<JobView>,
    pub queued: usize,
    pub queue: Vec<Queued>,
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
    pub failed: Option<String>,
    pub retrying: bool,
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
        .map(|job| {
            let queued = Queued {
                name: file_name(&job.source_file),
                profile: job.encode_toml.parent().map(file_name).unwrap_or_default(),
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
        let waiting: HashSet<PathBuf> = self.queue.drain(..).map(|(path, _)| path).collect();
        let running = self.job.as_ref().map(|job| &job.source);
        let (kept, new): (Vec<_>, Vec<_>) = scanned
            .into_iter()
            .filter(|(path, _)| Some(path) != running)
            .partition(|(path, _)| waiting.contains(path));
        self.queue = kept;
        self.queue.extend(new);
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

pub fn dequeue(job: &Job) {
    state().queue.retain(|(path, _)| *path != job.source_file);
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
        ..Finished::default()
    });
}

pub fn failed(reason: &str, retrying: bool) {
    let reason = crate::ext::short_reason(reason);
    state().finish(|name| Finished {
        name,
        failed: Some(reason),
        retrying,
        ..Finished::default()
    });
}

pub struct Warnings;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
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
    let (input_dir, output_dir) = (input_dir.to_owned(), output_dir.to_owned());
    std::thread::spawn(move || read_files(&input_dir, &output_dir, poll));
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
fn read_files(input_dir: &Path, output_dir: &Path, poll: Duration) {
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
        let due = {
            let state = state();
            state.job.is_some() && state.scanned.is_none_or(|at| at.elapsed() >= poll)
        };
        if due {
            let entries = crate::scanner::scan_quietly(input_dir, output_dir)
                .map(|jobs| queue_entries(jobs.iter().filter(|job| crate::job::RETRIES.due(job))));
            match entries {
                Ok(entries) => state().requeue(entries, Instant::now()),
                Err(_) => state().scanned = Some(Instant::now()),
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
mod tests;
