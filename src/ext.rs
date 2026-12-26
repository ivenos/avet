use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const DISK_FULL: [&str; 4] = ["No space left", "ENOSPC", "Disk quota exceeded", "EDQUOT"];

const UNREACHABLE: [&str; 9] = [
    "Host is down",
    "No route to host",
    "Transport endpoint is not connected",
    "Connection reset by peer",
    "Connection timed out",
    "Stale file handle",
    "Network is unreachable",
    "Network is down",
    "Software caused connection abort",
];

static DISK_FULL_ARGS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

static SPAWNING: RwLock<()> = RwLock::new(());

/// ffmpeg input options that decode AV1 without its film grain, as avet reads it for the encoder.
pub const WITHOUT_FILM_GRAIN: [&str; 2] = ["-export_side_data", "film_grain"];

/// Resolves an external CLI tool: sibling of the avet binary first, then PATH.
pub fn external_bin(name: &str) -> OsString {
    if let Some(sibling) = sibling_of_exe(name)
        && is_executable(&sibling)
    {
        return sibling.into_os_string();
    }

    OsString::from(name)
}

/// A neighbor that exists but is not executable must not shadow a working copy on PATH.
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn sibling_of_exe(file_name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    Some(dir.join(file_name))
}

pub fn spawn(cmd: &mut Command, what: &str) -> Result<Child> {
    note_disk_full_args(cmd);
    let _spawning = SPAWNING.read().unwrap_or_else(PoisonError::into_inner);
    match cmd.process_group(0).spawn() {
        Ok(child) => Ok(child),
        Err(e) if e.kind() == std::io::ErrorKind::ArgumentListTooLong => {
            Err(e).with_context(|| format!("start {what}"))
        }
        Err(e) => Err(e)
            .with_context(|| format!("start {what}"))
            .context(crate::job::Transient),
    }
}

pub fn output_with_timeout(cmd: &mut Command, secs: u64, what: &str) -> Result<Output> {
    let mut child = spawn(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        what,
    )?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());

    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut pause = Duration::from_millis(1);
    loop {
        match child
            .try_wait()
            .with_context(|| format!("wait for {what}"))?
        {
            Some(status) => {
                let out = Output {
                    status,
                    stdout: stdout.join().unwrap_or_default(),
                    stderr: stderr.join().unwrap_or_default(),
                };
                let said = String::from_utf8_lossy(&out.stderr);
                if ffmpeg_stopped(what, status)
                    || (what.starts_with("ffmpeg") && lost_the_input(&said))
                {
                    return Err(tool_error(what, status, &said));
                }
                return Ok(out);
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                // Not a plain wait(): a child wedged in uninterruptible I/O on a dead
                // share never reaps, and waiting on it hangs the daemon for good.
                let reaped = wait_briefly(&mut child);
                if !reaped {
                    tracing::warn!("{what} did not react to the kill - leaving it behind");
                }
                // Transient: a share that stopped answering or a GPU mid-reset comes back.
                return Err(anyhow::Error::new(crate::job::Transient).context(format!(
                    "{what} did not finish within {secs}s - killed{}",
                    last_output(stderr)
                )));
            }
            None => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(16));
            }
        }
    }
}

pub fn whole_file_timeout(path: &Path, base: u64) -> u64 {
    base + std::fs::metadata(path).map_or(0, |m| m.len() / 10_000_000)
}

/// What the tool said before it wedged, as a suffix for the timeout error. Polled rather
/// than joined: a grandchild holding the pipe open would block the join forever.
fn last_output(handle: JoinHandle<Vec<u8>>) -> String {
    const LINES: usize = 15;

    let deadline = Instant::now() + Duration::from_secs(2);
    while !handle.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if !handle.is_finished() {
        return String::new();
    }
    let raw = handle.join().unwrap_or_default();
    let text = String::from_utf8_lossy(&raw);
    let text = text.trim_end();
    if text.is_empty() {
        return String::new();
    }
    format!(":\n{}", tail(text, LINES))
}

pub fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text
        .trim()
        .lines()
        .map(without_counter)
        .filter(|l| !l.is_empty())
        .collect();
    let skipped = all.len().saturating_sub(lines);
    let kept = all[skipped..].join("\n");
    if skipped == 0 {
        kept
    } else {
        format!("[{skipped} earlier lines]\n{kept}")
    }
}

/// SVT-AV1 rewrites its frame counter in place with backspaces and prints its last words behind it.
fn without_counter(line: &str) -> &str {
    match line.rsplit_once('\u{8}') {
        Some((_, rest)) => rest.trim_start_matches(|c: char| c == ' ' || c.is_ascii_digit()),
        None => line,
    }
}

fn wait_briefly(child: &mut std::process::Child) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    false
}

pub fn exit_within(
    child: &mut std::process::Child,
    wait: Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => return None,
        }
    }
}

pub fn short_reason(reason: &str) -> String {
    let mut lines = reason.lines().map(str::trim).filter(|l| !l.is_empty());
    let step = lines.next().unwrap_or_default();
    match lines
        .filter(|l| !aftermath(l))
        .next_back()
        .map(without_address)
    {
        Some(cause) if step.ends_with(':') => format!("{step} {cause}"),
        Some(cause) => format!("{step}: {cause}"),
        None => step.to_owned(),
    }
}

/// ffmpeg repeats a muxer's or encoder's error from its output threads after the line that names it.
fn aftermath(line: &str) -> bool {
    let wrapper = ["[out#", "[vost#", "[aost#", "[sost#", "[dost#"];
    line.starts_with("Last message repeated")
        || line == "Conversion failed!"
        || (line.starts_with('[') && line.ends_with(" earlier lines]"))
        || wrapper.iter().any(|w| line.starts_with(w))
}

fn without_address(line: &str) -> String {
    match line
        .find(" @ 0x")
        .and_then(|at| Some((at, at + line[at..].find(']')?)))
    {
        Some((at, end)) => format!("{}{}", &line[..at], &line[end..]),
        None => line.to_owned(),
    }
}

/// The error for a tool that ran and failed. A tool stopped from outside (the OOM killer,
/// Ctrl-C) and a full disk both clear on their own; a tool that crashed does not.
pub fn tool_error(what: &str, status: std::process::ExitStatus, message: &str) -> anyhow::Error {
    let err = anyhow::anyhow!("{what} failed ({status}):\n{}", tail(message, 40));
    if stopped_from_outside(what, status) {
        err.context(crate::job::Killed)
            .context(crate::job::Transient)
    } else if out_of_space(message) || unreachable(message) {
        err.context(crate::job::Transient)
    } else {
        err
    }
}

/// ffmpeg and mkvmerge take a read error for the end of the file. ffmpeg even exits with 0.
pub fn lost_the_input(message: &str) -> bool {
    ["Error during demuxing: ", "end of file error / "]
        .iter()
        .flat_map(|before| message.split(before).skip(1))
        .any(|error| {
            UNREACHABLE
                .iter()
                .chain(&["Input/output error"])
                .any(|e| error.starts_with(e))
        })
}

fn unreachable(message: &str) -> bool {
    unindented(message).any(|l| {
        UNREACHABLE.iter().any(|e| {
            l.ends_with(&format!(": {e}")) || l.contains(&format!("end of file error / {e}"))
        })
    })
}

pub fn stopped_from_outside(what: &str, status: std::process::ExitStatus) -> bool {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGKILL, SIGTERM};
    use std::os::unix::process::ExitStatusExt;
    matches!(status.signal(), Some(SIGHUP | SIGINT | SIGKILL | SIGTERM))
        || ffmpeg_stopped(what, status)
}

/// ffmpeg catches SIGTERM and SIGINT and exits with 255.
fn ffmpeg_stopped(what: &str, status: std::process::ExitStatus) -> bool {
    what.starts_with("ffmpeg") && status.code() == Some(255)
}

fn note_disk_full_args(cmd: &Command) {
    let mut noted = DISK_FULL_ARGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let paths = cmd
        .get_args()
        .map(|a| a.to_string_lossy())
        .filter(|a| a.contains('/'));
    for arg in paths.filter(|a| DISK_FULL.iter().any(|m| a.contains(m))) {
        // mkvmerge's JSON output carries file names escaped.
        if let Ok(json) = serde_json::to_string(arg.as_ref()) {
            noted.insert(json[1..json.len() - 1].to_string());
        }
        // av_log prints these control bytes as '?'.
        noted.insert(arg.replace(|c: char| matches!(c, '\0'..='\x07' | '\x0e'..='\x1f'), "?"));
        noted.insert(arg.into_owned());
    }
}

/// mkvmerge words it "No space left to write to".
fn out_of_space(message: &str) -> bool {
    let noted = DISK_FULL_ARGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut longest_first: Vec<&String> = noted.iter().collect();
    longest_first.sort_by_key(|arg| std::cmp::Reverse(arg.len()));
    let said = longest_first.iter().fold(message.to_string(), |text, arg| {
        text.replace(arg.as_str(), "")
    });
    unindented(&said).any(|l| DISK_FULL.iter().any(|m| l.contains(m)))
}

/// ffmpeg indents the source's metadata.
fn unindented(message: &str) -> impl Iterator<Item = &str> {
    message
        .lines()
        .filter(|l| !l.starts_with(char::is_whitespace))
}

/// mkvmerge otherwise words its messages in the user's language, and under a locale without UTF-8 drops the non-ASCII bytes of its arguments.
pub fn mkvmerge() -> Command {
    mkvtoolnix("mkvmerge")
}

pub fn mkvpropedit() -> Command {
    mkvtoolnix("mkvpropedit")
}

fn mkvtoolnix(tool: &str) -> Command {
    let mut cmd = Command::new(external_bin(tool));
    cmd.env("LC_ALL", "C.UTF-8")
        .args(["--ui-language", "en_US"]);
    cmd
}

pub fn mkvmerge_output(cmd: &mut Command, secs: u64, what: &str) -> Result<Output> {
    let out = output_with_timeout(cmd, secs, what)?;
    let said = String::from_utf8_lossy(&out.stdout);
    if out.status.code().unwrap_or(2) >= 2 || lost_the_input(&said) {
        return Err(tool_error(what, out.status, &said));
    }
    Ok(out)
}

/// `Child::drop` does not wait, so a tool left behind by an early return stays a zombie.
pub fn reap(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// A tool between fork and the switch to its own group would escape the kill.
pub fn exit_with_tools(code: i32) -> ! {
    let _no_new_tools = SPAWNING.write().unwrap_or_else(PoisonError::into_inner);
    unsafe extern "C" {
        fn kill(pid: std::os::raw::c_int, sig: std::os::raw::c_int) -> std::os::raw::c_int;
    }
    for leader in tool_group_leaders(std::process::id()) {
        if let Ok(group) = i32::try_from(leader) {
            unsafe { kill(-group, signal_hook::consts::SIGKILL) };
        }
    }
    std::process::exit(code)
}

/// Only children not reaped yet: the id of a reaped one may belong to another process by now.
fn tool_group_leaders(parent: u32) -> Vec<u32> {
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    procs
        .flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            let (ppid, group) = parent_and_group(&stat)?;
            (ppid == parent && group == pid).then_some(pid)
        })
        .collect()
}

/// The command name in parentheses may hold spaces and parentheses itself.
fn parent_and_group(stat: &str) -> Option<(u32, u32)> {
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
}

fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    })
}

pub fn drain_text<R: Read + Send + 'static>(pipe: Option<R>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// `args` has to request JSON. A whole-file query needs [`ffprobe_json_with_timeout`].
pub fn ffprobe_json<T: DeserializeOwned>(args: &[&str], input: &Path) -> Result<T> {
    ffprobe_json_with_timeout(args, input, 120)
}

pub fn ffprobe_json_with_timeout<T: DeserializeOwned>(
    args: &[&str],
    input: &Path,
    secs: u64,
) -> Result<T> {
    let mut cmd = Command::new(external_bin("ffprobe"));
    cmd.args(args).arg(input);
    let out = output_with_timeout(&mut cmd, secs, "ffprobe")?;
    if !out.status.success() {
        return Err(tool_error(
            "ffprobe",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    serde_json::from_slice(&out.stdout).context("parse ffprobe json")
}

#[cfg(test)]
mod tests;
