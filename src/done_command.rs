use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

static PROGRAM: OnceLock<PathBuf> = OnceLock::new();

const TIMEOUT: Duration = Duration::from_secs(3600);
const LAST_OUTPUT: Duration = Duration::from_secs(1);

pub fn init(value: Option<OsString>) {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return;
    };
    let search = std::env::var_os("PATH").unwrap_or_default();
    let program = find(Path::new(&value), &search).unwrap_or_else(|| {
        let program = PathBuf::from(&value);
        tracing::warn!("DONE_COMMAND {} is no executable file", program.display());
        std::path::absolute(&program).unwrap_or(program)
    });
    let _ = PROGRAM.set(program);
}

fn find(program: &Path, search: &OsStr) -> Option<PathBuf> {
    let bare = program.components().count() == 1;
    std::path::absolute(program)
        .into_iter()
        .chain(
            std::env::split_paths(search)
                .filter(|_| bare)
                .map(|dir| dir.join(program)),
        )
        .find(|path| crate::ext::is_executable(path))
}

/// `result` holds the output, or why the video failed.
pub fn run(stem: &str, encode_toml: &Path, source: &Path, result: Result<&Path, &str>) {
    if let Some(program) = PROGRAM.get() {
        let _doing = crate::status::doing("running DONE_COMMAND");
        run_program(program, TIMEOUT, stem, encode_toml, source, result);
    }
}

fn run_program(
    program: &Path,
    timeout: Duration,
    stem: &str,
    encode_toml: &Path,
    source: &Path,
    result: Result<&Path, &str>,
) {
    let (status, output, reason) = match result {
        Ok(output) => ("done", output.as_os_str(), ""),
        Err(reason) => ("failed", OsStr::new(""), reason),
    };
    let mut cmd = Command::new(program);
    cmd.env("AVET_STATUS", status)
        .env("AVET_SOURCE", source)
        .env("AVET_OUTPUT", output)
        .env("AVET_PROFILE", crate::scanner::profile_name(encode_toml))
        // The environment takes no NUL byte.
        .env("AVET_REASON", reason.replace('\0', ""))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    tracing::info!("[{stem}] running DONE_COMMAND");
    let what = format!("DONE_COMMAND {}", program.display());
    let mut child = match crate::ext::spawn(&mut cmd, &what) {
        Ok(child) => child,
        Err(e) => {
            tracing::warn!("[{stem}] {}", crate::job::reason(&e));
            return;
        }
    };
    let said = Arc::new(Mutex::new(Vec::new()));
    let readers = [
        child.stdout.take().map(|p| collect(p, &said)),
        child.stderr.take().map(|p| collect(p, &said)),
    ];
    let status = crate::ext::exit_within(&mut child, timeout);
    if status.is_none() {
        crate::ext::kill_group(&mut child);
    }
    // A program it left in the background can hold the pipes open for as long as it runs.
    let deadline = std::time::Instant::now() + LAST_OUTPUT;
    while readers.iter().flatten().any(|r| !r.is_finished()) && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    let said = said.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let said = crate::ext::tail(&String::from_utf8_lossy(&said), 20);
    let said = if said.is_empty() {
        said
    } else {
        format!(":\n{said}")
    };
    match status {
        Some(status) if status.success() => tracing::info!("[{stem}] DONE_COMMAND finished{said}"),
        Some(status) => tracing::warn!("[{stem}] DONE_COMMAND failed ({status}){said}"),
        None => tracing::warn!(
            "[{stem}] DONE_COMMAND did not finish within {}s - killed{said}",
            timeout.as_secs()
        ),
    }
}

fn collect(
    mut pipe: impl Read + Send + 'static,
    said: &Arc<Mutex<Vec<u8>>>,
) -> std::thread::JoinHandle<()> {
    const KEPT: usize = 64 * 1024;

    let said = Arc::clone(said);
    std::thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = pipe.read(&mut buf) {
            let mut said = said.lock().unwrap_or_else(PoisonError::into_inner);
            said.extend_from_slice(&buf[..n]);
            let extra = said.len().saturating_sub(KEPT);
            said.drain(..extra);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("done.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn run_in(dir: &Path, body: &str, timeout: Duration, result: Result<&Path, &str>) {
        run_program(
            &script(dir, body),
            timeout,
            "film",
            Path::new("/in/my movies/encode.toml"),
            Path::new("/in/processed/a film.mkv"),
            result,
        );
    }

    #[test]
    fn a_bare_name_is_looked_up_on_path_and_a_path_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let search = std::env::join_paths(["/nowhere".as_ref(), dir.path()]).unwrap();
        let script = dir.path().join("done-command-test.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        let name = Path::new("done-command-test.sh");
        assert_eq!(find(name, &search), None, "not executable");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find(name, &search), Some(script.clone()));
        assert_eq!(find(&script, OsStr::new("")), Some(script));
        assert_eq!(find(&Path::new("sub").join(name), &search), None);
    }

    #[test]
    fn the_command_learns_the_result_the_files_and_the_profile() {
        let dir = tempfile::TempDir::new().unwrap();
        let out = dir.path().join("said");
        let body = format!(
            "printf '%s|%s|%s|%s|%s' \"$AVET_STATUS\" \"$AVET_SOURCE\" \"$AVET_OUTPUT\" \"$AVET_PROFILE\" \"$AVET_REASON\" > '{}'",
            out.display()
        );
        let ten = Duration::from_secs(10);
        run_in(dir.path(), &body, ten, Ok(Path::new("/out/a film.mkv")));
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            "done|/in/processed/a film.mkv|/out/a film.mkv|my movies|"
        );
        run_in(dir.path(), &body, ten, Err("no video\0 track"));
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            "failed|/in/processed/a film.mkv||my movies|no video track"
        );
    }

    #[test]
    fn a_command_that_hangs_is_killed_with_what_it_started() {
        let dir = tempfile::TempDir::new().unwrap();
        let mark = dir.path().join("late");
        let started = std::time::Instant::now();
        let body = format!("(sleep 3; touch '{}') & wait", mark.display());
        run_in(
            dir.path(),
            &body,
            Duration::from_millis(200),
            Err("no video track"),
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        std::thread::sleep(Duration::from_secs(4));
        assert!(!mark.exists());
    }

    #[test]
    fn a_program_left_in_the_background_holds_nothing_up() {
        let dir = tempfile::TempDir::new().unwrap();
        let started = std::time::Instant::now();
        run_in(
            dir.path(),
            "echo said; sleep 20 &",
            Duration::from_secs(60),
            Ok(Path::new("/out/film.mkv")),
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
