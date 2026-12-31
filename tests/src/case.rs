use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::io::{Read, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;

pub struct Output {
    pub ok: bool,
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Output {
    /// As `$(...)` gives it: without the trailing newlines.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout)
            .trim_end_matches('\n')
            .to_string()
    }
}

pub struct Cmd {
    command: Command,
    stdin: Option<Vec<u8>>,
}

impl Cmd {
    pub fn new(program: impl AsRef<OsStr>) -> Cmd {
        Cmd {
            command: Command::new(program),
            stdin: None,
        }
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Cmd {
        self.command.arg(arg);
        self
    }

    /// One argument per word of WORDS. An argument with a space in it goes through `arg`.
    pub fn args(mut self, words: &str) -> Cmd {
        self.command.args(words.split_whitespace());
        self
    }

    pub fn each<I, S>(mut self, args: I) -> Cmd
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(args);
        self
    }

    pub fn stdin(mut self, data: impl Into<Vec<u8>>) -> Cmd {
        self.stdin = Some(data.into());
        self
    }

    pub fn output(self) -> Output {
        let Cmd { mut command, stdin } = self;
        command.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                return Output {
                    ok: false,
                    code: 127,
                    stdout: Vec::new(),
                    stderr: error.to_string(),
                };
            }
        };
        let pipe = child.stdin.take();
        let output = std::thread::scope(|scope| {
            scope.spawn(move || {
                if let (Some(mut pipe), Some(data)) = (pipe, stdin) {
                    let _ = pipe.write_all(&data);
                }
            });
            child.wait_with_output()
        });
        match output {
            Ok(output) => Output {
                ok: output.status.success(),
                code: output.status.code().unwrap_or(128),
                stdout: output.stdout,
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
            Err(error) => Output {
                ok: false,
                code: 127,
                stdout: Vec::new(),
                stderr: error.to_string(),
            },
        }
    }

    /// Standard output and standard error in one stream, as `2>&1` gives them.
    pub fn merged(self) -> Output {
        let Cmd { mut command, stdin } = self;
        let failed = |error: std::io::Error| Output {
            ok: false,
            code: 127,
            stdout: Vec::new(),
            stderr: error.to_string(),
        };
        let (mut reader, writer) = match std::io::pipe() {
            Ok(pipe) => pipe,
            Err(error) => return failed(error),
        };
        let second = match writer.try_clone() {
            Ok(second) => second,
            Err(error) => return failed(error),
        };
        command.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        command.stdout(writer).stderr(second);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return failed(error),
        };
        drop(command);
        let pipe = child.stdin.take();
        let mut stdout = Vec::new();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                if let (Some(mut pipe), Some(data)) = (pipe, stdin) {
                    let _ = pipe.write_all(&data);
                }
            });
            let _ = reader.read_to_end(&mut stdout);
        });
        match child.wait() {
            Ok(status) => Output {
                ok: status.success(),
                code: status.code().unwrap_or(128),
                stdout,
                stderr: String::new(),
            },
            Err(error) => failed(error),
        }
    }

    pub fn ok(self) -> bool {
        self.output().ok
    }

    pub fn stdout(self) -> String {
        self.output().text()
    }

    pub fn both(self) -> String {
        self.merged().text()
    }

    pub fn bytes(self) -> Vec<u8> {
        self.output().stdout
    }
}

pub fn docker() -> Cmd {
    Cmd::new("docker")
}

static COLOR: LazyLock<Regex> = LazyLock::new(|| Regex::new("\x1b\\[[0-9;]*m").unwrap());

pub fn strip_colors(text: &str) -> String {
    COLOR.replace_all(text, "").into_owned()
}

pub fn sleep(seconds: f64) {
    std::thread::sleep(Duration::from_secs_f64(seconds));
}

pub fn nonempty(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.len() > 0)
}

pub fn size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| meta.len())
}

/// The file as text, empty for a file that can't be read.
pub fn read(path: &Path) -> String {
    std::fs::read(path).map_or(String::new(), |bytes| {
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

pub fn mkdirs(path: &Path) {
    std::fs::create_dir_all(path)
        .unwrap_or_else(|error| panic!("mkdir {}: {error}", path.display()));
}

/// Writes the file and the folders above it.
pub fn write(path: &Path, content: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        mkdirs(parent);
    }
    std::fs::write(path, content)
        .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
}

/// Copies the file and creates the folders above the copy.
pub fn copy(from: &Path, to: &Path) {
    if let Some(parent) = to.parent() {
        mkdirs(parent);
    }
    std::fs::copy(from, to)
        .unwrap_or_else(|error| panic!("copy {} to {}: {error}", from.display(), to.display()));
}

pub fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .unwrap_or_else(|error| panic!("chmod {}: {error}", path.display()));
}

/// The label of every container the tests start.
pub const LABEL: &str = "avet-test";

/// The ID TEST_IMAGE had when the nextest run started.
pub fn image() -> String {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let tag = std::env::var("TEST_IMAGE")
            .ok()
            .filter(|image| !image.is_empty())
            .unwrap_or_else(|| "avet:test".to_string());
        pinned(&tag).unwrap_or(tag)
    })
    .clone()
}

fn pinned(tag: &str) -> Option<String> {
    let run = std::env::var("NEXTEST_RUN_ID")
        .ok()
        .filter(|run| !run.is_empty())?;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-image");
    mkdirs(path.parent()?);
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .ok()?;
    file.lock().ok()?;
    let mut held = String::new();
    file.read_to_string(&mut held).ok()?;
    if let Some((of, id)) = held.split_once('\n')
        && of == run
    {
        return Some(id.to_string());
    }
    let inspect = docker().args("image inspect -f {{.Id}}").arg(tag).output();
    if !inspect.ok {
        return None;
    }
    let id = inspect.text();
    file.set_len(0).ok()?;
    file.seek(std::io::SeekFrom::Start(0)).ok()?;
    write!(file, "{run}\n{id}").ok()?;
    Some(id)
}

/// The owner of PATH as `uid:gid`, for `docker run --user`.
pub fn owner(path: &Path) -> String {
    let meta =
        std::fs::metadata(path).unwrap_or_else(|error| panic!("stat {}: {error}", path.display()));
    format!("{}:{}", meta.uid(), meta.gid())
}

static CONTAINERS: AtomicUsize = AtomicUsize::new(0);

/// A container whose `docker run` stays attached, so a signal to the test's process group stops it.
pub struct Container {
    name: String,
    child: Mutex<Child>,
    log: Arc<Mutex<Vec<u8>>>,
    reader: Mutex<Option<JoinHandle<()>>>,
    code: Mutex<Option<i32>>,
}

impl Container {
    /// `docker run --rm` with the arguments RUN adds, back once the container runs or has ended.
    pub fn start(run: impl FnOnce(Cmd) -> Cmd) -> Container {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let name = format!(
            "{LABEL}-{}-{started}-{}",
            std::process::id(),
            CONTAINERS.fetch_add(1, Ordering::Relaxed)
        );
        let Cmd { mut command, .. } = run(docker()
            .args("run --rm --name")
            .arg(&name)
            .arg("--label")
            .arg(LABEL));
        let (mut reader, writer) = std::io::pipe().expect("pipe");
        command
            .stdin(Stdio::null())
            .stdout(writer.try_clone().expect("pipe"))
            .stderr(writer);
        let child = command
            .spawn()
            .unwrap_or_else(|error| panic!("docker run: {error}"));
        drop(command);
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        let reader = std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            while let Ok(read) = reader.read(&mut buffer)
                && read > 0
            {
                sink.lock().unwrap().extend_from_slice(&buffer[..read]);
            }
        });
        let container = Container {
            name,
            child: Mutex::new(child),
            log,
            reader: Mutex::new(Some(reader)),
            code: Mutex::new(None),
        };
        for _ in 0..1200 {
            if !container.running()
                || docker()
                    .args("inspect -f {{.State.Running}}")
                    .arg(&container.name)
                    .stdout()
                    == "true"
            {
                break;
            }
            sleep(0.05);
        }
        container
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// What the container has written so far, standard output and standard error in one.
    pub fn log(&self) -> String {
        String::from_utf8_lossy(&self.log.lock().unwrap()).into_owned()
    }

    pub fn running(&self) -> bool {
        matches!(self.child.lock().unwrap().try_wait(), Ok(None))
    }

    pub fn exec(&self) -> Cmd {
        docker().arg("exec").arg(&self.name)
    }

    pub fn signal(&self, signal: &str) {
        docker()
            .arg("kill")
            .arg(format!("--signal={signal}"))
            .arg(&self.name)
            .output();
    }

    /// Removes the container. The exit code is that of the container, or of `docker run` if it never started.
    pub fn remove(&self) -> i32 {
        let mut code = self.code.lock().unwrap();
        if code.is_none() {
            docker().args("rm -f").arg(&self.name).output();
            let status = self.child.lock().unwrap().wait();
            if let Some(reader) = self.reader.lock().unwrap().take() {
                let _ = reader.join();
            }
            *code = Some(status.ok().and_then(|status| status.code()).unwrap_or(125));
        }
        code.unwrap_or(125)
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        self.remove();
    }
}

/// A container that idles, for `docker exec`. DIR and the mounts have the same paths inside it.
pub struct Tools {
    container: Container,
    dir: PathBuf,
}

impl Tools {
    /// MOUNTS are host folders, read-only where the flag is set. Commands run in DIR.
    pub fn start(image: &str, user: Option<&str>, mounts: &[(&Path, bool)], dir: &Path) -> Tools {
        let container = Container::start(|mut run| {
            run = run.args("--init --security-opt label=disable");
            if let Some(user) = user {
                run = run.arg("--user").arg(user);
            }
            for (folder, read_only) in mounts {
                run = run.arg("-v").arg(format!(
                    "{0}:{0}{1}",
                    folder.display(),
                    if *read_only { ":ro" } else { "" }
                ));
            }
            run.args("--entrypoint sleep").arg(image).arg("infinity")
        });
        if !container.running() {
            panic!(
                "could not start a container from {image}: {}",
                container.log().trim()
            );
        }
        Tools {
            container,
            dir: dir.to_path_buf(),
        }
    }

    pub fn cmd(&self, program: &str) -> Cmd {
        docker()
            .args("exec -i -w")
            .arg(&self.dir)
            .arg(self.container.name())
            .arg(program)
    }

    pub fn container(&self) -> &str {
        self.container.name()
    }
}

/// The state of one case: its scratch folder, its failed checks and the log of its last avet.
/// The folders of one job, with the profile folder `p` in `input`.
pub struct Job {
    pub input: PathBuf,
    pub output: PathBuf,
}

impl Job {
    fn new(dir: &Path) -> Job {
        let job = Job {
            input: dir.join("in"),
            output: dir.join("out"),
        };
        mkdirs(&job.input.join("p"));
        mkdirs(&job.output);
        job
    }

    pub fn profile(&self) -> PathBuf {
        self.input.join("p/encode.toml")
    }

    pub fn write_profile(&self, text: &str) {
        write(&self.profile(), text);
    }

    pub fn source(&self, name: &str) -> PathBuf {
        self.input.join("p").join(name)
    }

    pub fn result(&self) -> PathBuf {
        self.output.join("test.mkv")
    }

    /// A file in the temp folder avet keeps for `test.mkv`.
    pub fn state(&self, file: &str) -> PathBuf {
        self.output.join(".avet_test").join(file)
    }
}

// A test that nextest stops with a signal ends without dropping its T.
fn remove_leftovers() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let pid = name
            .strip_prefix(&format!("{LABEL}-"))
            .and_then(|rest| rest.split('-').next())
            .filter(|pid| !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()));
        if pid.is_some_and(|pid| !Path::new("/proc").join(pid).exists()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub struct T {
    pub dir: PathBuf,
    base: PathBuf,
    scratch: PathBuf,
    user: String,
    tools: OnceLock<Tools>,
    counter: AtomicUsize,
    quiet: AtomicBool,
    bitstreams_lost: AtomicBool,
    errors: Mutex<Vec<String>>,
    logs: Mutex<String>,
    reported: Mutex<String>,
}

impl T {
    /// The scratch folder is named after the test, which is the name of its thread.
    pub fn new() -> T {
        let thread = std::thread::current();
        let name: String = thread
            .name()
            .unwrap_or("case")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        remove_leftovers();
        let base = std::env::temp_dir().join(format!("{LABEL}-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("w");
        let scratch = base.join("tmp");
        mkdirs(&dir);
        mkdirs(&scratch);
        T {
            user: owner(&base),
            dir,
            base,
            scratch,
            tools: OnceLock::new(),
            counter: AtomicUsize::new(0),
            quiet: AtomicBool::new(false),
            bitstreams_lost: AtomicBool::new(false),
            errors: Mutex::new(Vec::new()),
            logs: Mutex::new(String::new()),
            reported: Mutex::new(String::new()),
        }
    }

    /// Records a failed check. The case goes on and fails at its end.
    pub fn fail(&self, message: impl Display) {
        self.errors.lock().unwrap().push(message.to_string());
        if self.quiet.load(Ordering::Relaxed) {
            return;
        }
        let logs = self.logs.lock().unwrap();
        let mut reported = self.reported.lock().unwrap();
        if !logs.is_empty() && *logs != *reported {
            reported.clone_from(&logs);
            eprintln!("  [log of avet]");
            for line in strip_colors(&logs).lines() {
                eprintln!("  | {line}");
            }
        }
        eprintln!("  > {message}");
    }

    /// The failures CHECK records, which don't count for the case.
    pub fn caught(&self, check: impl FnOnce()) -> Vec<String> {
        let before = std::mem::take(&mut *self.errors.lock().unwrap());
        self.quiet.store(true, Ordering::Relaxed);
        check();
        self.quiet.store(false, Ordering::Relaxed);
        std::mem::replace(&mut *self.errors.lock().unwrap(), before)
    }

    /// While LOST, `av1_bitstream` extracts nothing, as with a bitstream that can't be read.
    pub fn lose_bitstreams(&self, lost: bool) {
        self.bitstreams_lost.store(lost, Ordering::Relaxed);
    }

    pub fn bitstreams_lost(&self) -> bool {
        self.bitstreams_lost.load(Ordering::Relaxed)
    }

    /// A fixture. The fixtures are shared by all cases, so a case copies what it changes or hands to avet.
    pub fn fixture(&self, name: &str) -> PathBuf {
        crate::fixtures::dir().join(name)
    }

    pub fn asset(&self, name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join(name)
    }

    /// The folders `in` and `out` of a job in `dir`, with the profile folder `in/p`.
    pub fn folders(&self) -> (PathBuf, PathBuf) {
        let job = self.job();
        (job.input, job.output)
    }

    pub fn job(&self) -> Job {
        Job::new(&self.dir)
    }

    /// A job in the folder NAME of `dir`, for a case with several jobs.
    pub fn job_in(&self, name: &str) -> Job {
        Job::new(&self.dir.join(name))
    }

    /// A path no other call returns, outside `dir`.
    pub fn tmp(&self) -> PathBuf {
        self.scratch
            .join(self.counter.fetch_add(1, Ordering::Relaxed).to_string())
    }

    fn tools(&self) -> &Tools {
        self.tools.get_or_init(|| {
            Tools::start(
                &image(),
                Some(&self.user),
                &[(&self.base, false), (&crate::fixtures::dir(), true)],
                &self.base,
            )
        })
    }

    /// The container the tools of this case run in.
    pub fn tools_container(&self) -> &str {
        self.tools().container()
    }

    /// PROGRAM from the avet image. It sees the folders of this case and the fixtures under their host paths.
    pub fn tool(&self, program: &str) -> Cmd {
        self.tools().cmd(program)
    }

    pub fn ffmpeg(&self) -> Cmd {
        self.tool("ffmpeg")
    }

    /// ffmpeg that overwrites, reads no terminal and prints errors only.
    pub fn ff(&self) -> Cmd {
        self.tool("ffmpeg")
            .args("-nostdin -y -hide_banner -loglevel error")
    }

    pub fn ffprobe(&self) -> Cmd {
        self.tool("ffprobe")
    }

    pub fn mkvmerge(&self) -> Cmd {
        self.tool("mkvmerge")
    }

    /// `docker run` with the label and the user of the other containers of a case.
    pub fn docker_run(&self) -> Cmd {
        docker()
            .args("run --label")
            .arg(LABEL)
            .arg("--user")
            .arg(&self.user)
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    /// The log of the last avet, without color codes.
    pub fn logs(&self) -> String {
        strip_colors(&self.logs.lock().unwrap())
    }

    pub fn logs_raw(&self) -> String {
        self.logs.lock().unwrap().clone()
    }

    pub fn set_logs(&self, logs: String) {
        *self.logs.lock().unwrap() = logs;
    }

    /// The first capture group of PATTERN in the first log line that matches it, empty for none.
    pub fn log_capture(&self, pattern: &str) -> String {
        let pattern =
            Regex::new(pattern).unwrap_or_else(|error| panic!("pattern {pattern}: {error}"));
        self.logs()
            .lines()
            .find_map(|line| pattern.captures(line))
            .and_then(|found| found.get(1).map(|group| group.as_str().to_string()))
            .unwrap_or_default()
    }

    pub fn avet(&self, input: &Path, output: &Path) -> Avet<'_> {
        Avet {
            t: self,
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            cpus: std::env::var("TEST_CPUS")
                .ok()
                .filter(|value| !value.is_empty()),
            cpuset: None,
            processed: None,
            rust_log: "avet=debug".to_string(),
            software_gpu: false,
            stable_interval_ms: "100".to_string(),
            stalled_copy_ms: None,
            scene_repair: false,
            docker_args: Vec::new(),
            image: image(),
            args: Vec::new(),
        }
    }
}

impl Default for T {
    fn default() -> T {
        T::new()
    }
}

impl Drop for T {
    fn drop(&mut self) {
        self.tools.take();
        let _ = std::fs::remove_dir_all(&self.base);
        let failed = self.errors.lock().unwrap().len();
        if failed > 0 && !std::thread::panicking() {
            panic!("{failed} failed check(s)");
        }
    }
}

const SCENE_REPAIRS: [&str; 4] = [
    "extending the last chunk",
    "clamping scene",
    "dropping scene",
    "do not decode on their own",
];

/// One avet container. Without a setter it runs as a case that sets nothing wants it.
pub struct Avet<'a> {
    t: &'a T,
    input: PathBuf,
    output: PathBuf,
    cpus: Option<String>,
    cpuset: Option<String>,
    processed: Option<PathBuf>,
    rust_log: String,
    software_gpu: bool,
    stable_interval_ms: String,
    stalled_copy_ms: Option<String>,
    scene_repair: bool,
    docker_args: Vec<OsString>,
    image: String,
    args: Vec<OsString>,
}

impl<'a> Avet<'a> {
    /// The CPU share of the container, such as 0.5 to slow a job down.
    pub fn cpus(mut self, cpus: &str) -> Self {
        self.cpus = Some(cpus.to_string());
        self
    }

    pub fn cpuset(mut self, cpuset: &str) -> Self {
        self.cpuset = Some(cpuset.to_string());
        self
    }

    /// A host folder mounted as /input/processed.
    pub fn processed(mut self, folder: &Path) -> Self {
        self.processed = Some(folder.to_path_buf());
        self
    }

    pub fn rust_log(mut self, level: &str) -> Self {
        self.rust_log = level.to_string();
        self
    }

    /// Passes AVET_SOFTWARE_GPU=1.
    pub fn software_gpu(mut self) -> Self {
        self.software_gpu = true;
        self
    }

    /// AVET_STABLE_INTERVAL_MS, empty for avet's own interval.
    pub fn stable_interval_ms(mut self, interval: &str) -> Self {
        self.stable_interval_ms = interval.to_string();
        self
    }

    pub fn stalled_copy_ms(mut self, wait: &str) -> Self {
        self.stalled_copy_ms = Some(wait.to_string());
        self
    }

    /// The case expects avet to repair its scene list.
    pub fn scene_repair(mut self) -> Self {
        self.scene_repair = true;
        self
    }

    /// One more argument of `docker run`, before the image.
    pub fn docker_arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.docker_args.push(arg.as_ref().to_os_string());
        self
    }

    /// One `docker run` argument per word of WORDS.
    pub fn docker_args(mut self, words: &str) -> Self {
        self.docker_args
            .extend(words.split_whitespace().map(OsString::from));
        self
    }

    /// One more argument after the image.
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    /// One argument after the image per word of WORDS.
    pub fn args(mut self, words: &str) -> Self {
        self.args
            .extend(words.split_whitespace().map(OsString::from));
        self
    }

    fn container(&self, poll: &str) -> Container {
        let volume = |host: &Path, inside: &str| format!("{}:{inside}:z", host.display());
        Container::start(|mut run| {
            run = run.arg("--user").arg(&self.t.user);
            if let Some(cpus) = &self.cpus {
                run = run.arg(format!("--cpus={cpus}"));
            }
            if let Some(cpuset) = &self.cpuset {
                run = run.arg(format!("--cpuset-cpus={cpuset}"));
            }
            run = run
                .arg("-v")
                .arg(volume(&self.input, "/input"))
                .arg("-v")
                .arg(volume(&self.output, "/output"));
            if let Some(processed) = &self.processed {
                run = run.arg("-v").arg(volume(processed, "/input/processed"));
            }
            run = run
                .arg("-e")
                .arg(format!("POLL_INTERVAL={poll}"))
                .arg("-e")
                .arg(format!("RUST_LOG={}", self.rust_log));
            if self.software_gpu {
                run = run.args("-e AVET_SOFTWARE_GPU=1");
            }
            run = run.arg("-e").arg(format!(
                "AVET_STABLE_INTERVAL_MS={}",
                self.stable_interval_ms
            ));
            if let Some(wait) = &self.stalled_copy_ms {
                run = run.arg("-e").arg(format!("AVET_STALLED_COPY_MS={wait}"));
            }
            run.each(&self.docker_args)
                .arg(&self.image)
                .each(&self.args)
        })
    }

    /// Runs avet until EXPECTED is written and its job is logged as done, at most TIMEOUT_S. True once EXPECTED is there.
    pub fn run(self, expected: &Path, timeout_s: u64) -> bool {
        self.t.set_logs(String::new());
        let container = self.container("999999");
        let name = expected
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stem = name.strip_suffix(".mkv").unwrap_or(&name);
        // avet logs a line break in a name escaped, so only the last line of the name reads the same in the log.
        let tail = stem.lines().last().unwrap_or_default();
        let open = if stem.contains('\n') { "" } else { "[" };
        // Nothing retries with this poll interval, so a failed job is the end of the run.
        let failed_line = format!("{open}{tail}] job failed");
        for tick in 0..timeout_s * 5 {
            if nonempty(expected) {
                break;
            }
            if tick % 5 == 4
                && (strip_colors(&container.log()).contains(&failed_line) || !container.running())
            {
                break;
            }
            sleep(0.2);
        }
        // The file appears at mux time, and the source moves to processed/ several lines later.
        if nonempty(expected) {
            let done_line = format!("{open}{tail}] done");
            let done = (0..150).any(|_| {
                let done = strip_colors(&container.log()).contains(&done_line);
                if !done {
                    sleep(0.2);
                }
                done
            });
            if !done {
                self.t
                    .fail(format!("run: {stem} produced output but never logged done"));
            }
        }
        container.remove();
        self.t.set_logs(container.log());
        if !self.scene_repair {
            let logs = self.t.logs();
            if let Some(repair) = logs
                .lines()
                .find(|line| SCENE_REPAIRS.iter().any(|repair| line.contains(repair)))
            {
                self.t
                    .fail(format!("run: the scene list needed a repair: {repair}"));
            }
        }
        nonempty(expected)
    }

    /// Like `run`, and a missing EXPECTED is a failed check.
    pub fn must_run(self, expected: &Path, timeout_s: u64) {
        let t = self.t;
        if !self.run(expected, timeout_s) {
            t.fail(format!("no output: {}", expected.display()));
        }
    }

    /// Stops avet once LOG_PATTERN is logged or WAIT_S is up.
    pub fn run_timed(self, wait_s: u64, log_pattern: &str) {
        self.t.set_logs(String::new());
        let container = self.container("999999");
        for _ in 0..wait_s * 5 {
            if strip_colors(&container.log()).contains(log_pattern) {
                break;
            }
            sleep(0.2);
        }
        container.remove();
        self.t.set_logs(container.log());
    }

    /// Leaves avet running, for a case that acts on a live daemon.
    pub fn start(self, poll_interval: impl Display) -> Daemon<'a> {
        self.t.set_logs(String::new());
        Daemon {
            t: self.t,
            container: self.container(&poll_interval.to_string()),
        }
    }
}

pub struct Daemon<'a> {
    t: &'a T,
    container: Container,
}

impl Daemon<'_> {
    pub fn container(&self) -> &str {
        self.container.name()
    }

    /// Reads the log so far into the case, for its log assertions.
    pub fn logs(&self) -> String {
        self.t.set_logs(self.container.log());
        self.t.logs()
    }

    pub fn running(&self) -> bool {
        self.container.running()
    }

    fn wait(&self, timeout_s: u64, mut reached: impl FnMut() -> bool) -> bool {
        let reached = (0..timeout_s * 5).any(|_| {
            let reached = reached();
            if !reached {
                sleep(0.2);
            }
            reached
        });
        self.logs();
        reached
    }

    pub fn wait_for_log(&self, text: &str, timeout_s: u64) -> bool {
        self.wait(timeout_s, || {
            strip_colors(&self.container.log()).contains(text)
        })
    }

    pub fn wait_for_log_count(&self, text: &str, count: usize, timeout_s: u64) -> bool {
        self.wait(timeout_s, || {
            strip_colors(&self.container.log()).matches(text).count() >= count
        })
    }

    pub fn wait_for_file(&self, path: &Path, timeout_s: u64) -> bool {
        self.wait(timeout_s, || nonempty(path))
    }

    /// `docker exec` in the container of this avet.
    pub fn exec(&self) -> Cmd {
        self.container.exec()
    }

    pub fn signal(&self, signal: &str) {
        self.container.signal(signal);
    }

    /// SIGTERM, then the exit code, 124 for a container still running after TIMEOUT_S.
    pub fn stop(self, timeout_s: u64) -> i32 {
        self.signal("TERM");
        let stopped = self.wait(timeout_s, || !self.running());
        let code = self.container.remove();
        self.logs();
        if stopped { code } else { 124 }
    }

    /// The exit code once avet ends on its own, 124 for a container still running after TIMEOUT_S.
    pub fn ended(self, timeout_s: u64) -> i32 {
        let ended = self.wait(timeout_s, || !self.running());
        let code = self.container.remove();
        self.logs();
        if ended { code } else { 124 }
    }

    pub fn kill(self) {
        self.container.remove();
        self.logs();
    }
}
