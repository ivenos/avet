use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::config::Notify;
use crate::scanner::Job;

static TARGET: OnceLock<String> = OnceLock::new();

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(serde::Serialize)]
struct Message<'a> {
    title: String,
    body: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    format: &'static str,
}

fn target(value: Option<&str>) -> Result<Option<String>, &'static str> {
    match value.map(str::trim) {
        None | Some("") => Ok(None),
        Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
            Ok(Some(url.to_string()))
        }
        Some(_) => Err("NOTIFY_URL is no http:// or https:// address - sending no notifications"),
    }
}

pub fn init(value: Option<&str>) {
    match target(value) {
        Ok(Some(url)) => {
            let _ = TARGET.set(url);
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("{e}"),
    }
}

const LISTED: usize = 20;

#[derive(Default)]
struct Queue {
    done: Vec<(String, (u64, u64))>,
    secs: u64,
    failed: BTreeMap<String, String>,
    waiting: BTreeMap<String, String>,
    refused: BTreeMap<String, String>,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    done: Vec::new(),
    secs: 0,
    failed: BTreeMap::new(),
    waiting: BTreeMap::new(),
    refused: BTreeMap::new(),
});

fn in_queue(notify: &[Notify], add: impl FnOnce(&mut Queue)) {
    if notify.contains(&Notify::Queue) {
        add(&mut QUEUE.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

impl Queue {
    fn finished(&mut self, name: &str, sizes: (u64, u64), secs: u64) {
        self.failed.remove(name);
        self.waiting.remove(name);
        self.done.push((name.to_owned(), sizes));
        self.secs += secs;
    }

    fn failed(&mut self, name: &str, reason: &str) {
        self.waiting.remove(name);
        self.failed
            .insert(name.to_owned(), crate::ext::short_reason(reason));
    }

    fn waits(&mut self, name: &str, reason: &str) {
        self.waiting
            .insert(name.to_owned(), crate::ext::short_reason(reason));
    }

    fn leave_out_gone(&mut self, jobs: &[Job]) {
        self.waiting
            .retain(|name, _| jobs.iter().any(|j| j.name() == *name));
        self.refused
            .retain(|name, _| jobs.iter().any(|j| j.profile_name() == *name));
    }

    fn message(&self) -> Option<(String, String, &'static str)> {
        let videos = |n: usize| format!("{n} video{}", if n == 1 { "" } else { "s" });
        let (done, failed) = (self.done.len(), self.failed.len() + self.waiting.len());
        let mut title = Vec::new();
        if done > 0 {
            title.push(format!("{} done", videos(done)));
        }
        match failed {
            0 => {}
            n if done > 0 => title.push(format!("{n} failed")),
            n => title.push(format!("{} failed", videos(n))),
        }
        match self.refused.len() {
            0 => {}
            1 => title.push("1 profile has an error".into()),
            n => title.push(format!("{n} profiles have an error")),
        }
        let kind = match (done, title.len()) {
            (_, 0) => return None,
            (0, _) => "failure",
            (_, 1) => "success",
            _ => "warning",
        };
        let mut parts = Vec::new();
        if done > 0 {
            let (source, output) = self
                .done
                .iter()
                .fold((0, 0), |sum, (_, (s, o))| (sum.0 + s, sum.1 + o));
            parts.push(crate::job::done_summary(source, output, self.secs, &[]));
        }
        let mut list = |heading: &str, lines: Vec<String>| {
            if lines.is_empty() {
                return;
            }
            let more = lines.len().saturating_sub(LISTED);
            let mut shown: Vec<String> = lines.into_iter().take(LISTED).collect();
            if more > 0 {
                shown.push(format!("and {more} more"));
            }
            parts.push(format!("{heading}\n{}", shown.join("\n")));
        };
        let reasons = |of: &BTreeMap<String, String>| {
            of.iter()
                .map(|(name, reason)| format!("{name}: {reason}"))
                .collect()
        };
        list("Failed:", reasons(&self.failed));
        list("Failed for now:", reasons(&self.waiting));
        list(
            "Videos wait until the encode.toml is fixed:",
            reasons(&self.refused),
        );
        list(
            "Done:",
            self.done.iter().map(|(name, _)| name.clone()).collect(),
        );
        Some((
            format!("avet: {}", title.join(", ")),
            parts.join("\n\n"),
            kind,
        ))
    }
}

pub fn finished(notify: &[Notify], name: &str, summary: &str, sizes: (u64, u64), secs: u64) {
    in_queue(notify, |queue| queue.finished(name, sizes, secs));
    if notify.contains(&Notify::Done) {
        send(format!("avet: {name} is done"), summary, "success");
    }
}

pub fn failed(notify: &[Notify], name: &str, reason: &str) {
    in_queue(notify, |queue| queue.failed(name, reason));
    if notify.contains(&Notify::Failed) {
        send(
            format!("avet: {name} failed"),
            &failure_body(reason),
            "failure",
        );
    }
}

pub fn waits(notify: &[Notify], name: &str, reason: &str) {
    in_queue(notify, |queue| queue.waits(name, reason));
}

pub fn refused(notify: &[Notify], profile: &str, reason: &str) {
    in_queue(notify, |queue| {
        queue
            .refused
            .insert(profile.to_owned(), crate::ext::short_reason(reason));
    });
    if notify.contains(&Notify::Failed) {
        send(
            format!("avet: the profile {profile} has an error"),
            &failure_body(reason),
            "failure",
        );
    }
}

pub fn accepted(profile: &str) {
    let mut queue = QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
    queue.refused.remove(profile);
}

/// `jobs` are the videos still in the input folder.
pub fn queue_ended(jobs: &[Job]) {
    let mut queue = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(PoisonError::into_inner));
    queue.leave_out_gone(jobs);
    if let Some((title, body, kind)) = queue.message() {
        send(title, &body, kind);
    }
}

fn failure_body(reason: &str) -> String {
    let short = crate::ext::short_reason(reason);
    if short == reason.trim() {
        short
    } else {
        format!("{short}\n\n{reason}")
    }
}

fn send(title: String, body: &str, kind: &'static str) {
    let Some(url) = TARGET.get() else {
        return;
    };
    let message = Message {
        title,
        body,
        kind,
        format: "text",
    };
    if let Err(e) = post(url, &message) {
        tracing::warn!(
            target: crate::job::BESIDE_JOB,
            "could not send the notification to NOTIFY_URL: {e}"
        );
    }
}

fn post(url: &str, message: &Message) -> Result<(), ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    agent.post(url).send_json(message)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn notify_url_takes_only_http_and_https_addresses() {
        assert_eq!(target(None), Ok(None));
        assert_eq!(target(Some(" ")), Ok(None));
        assert_eq!(
            target(Some(" http://apprise:8000/notify/avet ")),
            Ok(Some("http://apprise:8000/notify/avet".into()))
        );
        assert_eq!(
            target(Some("https://example.com/notify")),
            Ok(Some("https://example.com/notify".into()))
        );
        let err = target(Some("tgram://123456:secret/987")).unwrap_err();
        assert!(!err.contains("secret"), "{err}");
    }

    fn receive_one() -> (String, std::thread::JoinHandle<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/notify/avet", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            (head, String::from_utf8(body).unwrap())
        });
        (url, server)
    }

    #[test]
    fn a_message_reaches_the_apprise_api_as_json() {
        let (url, server) = receive_one();
        let message = Message {
            title: "avet: movies/film.mkv is done".into(),
            body: "10.00 GB to 3.00 GB (30% of the source) in 2h 5m",
            kind: "success",
            format: "text",
        };
        post(&url, &message).unwrap();
        let (head, body) = server.join().unwrap();
        assert!(head.starts_with("POST /notify/avet "), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: application/json"),
            "{head}"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({
                "title": "avet: movies/film.mkv is done",
                "body": "10.00 GB to 3.00 GB (30% of the source) in 2h 5m",
                "type": "success",
                "format": "text",
            })
        );
    }

    #[test]
    fn an_address_nobody_listens_on_is_an_error() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let message = Message {
            title: "avet: film.mkv failed".into(),
            body: "no video stream",
            kind: "failure",
            format: "text",
        };
        assert!(post(&format!("http://127.0.0.1:{port}/notify"), &message).is_err());
    }

    #[test]
    fn the_queue_message_sums_up_all_videos_and_names_each_once() {
        let mut queue = Queue::default();
        assert!(queue.message().is_none());

        queue.finished("a.mkv", (4_000_000_000, 1_000_000_000), 3600);
        let (title, body, kind) = queue.message().unwrap();
        assert_eq!((title.as_str(), kind), ("avet: 1 video done", "success"));
        assert_eq!(
            body,
            "4.00 GB to 1.00 GB (25% of the source) in 1h00m\n\nDone:\na.mkv"
        );

        queue.waits("b.mkv", "ffmpeg failed:\ndisk full");
        queue.waits("c.mkv", "no GPU");
        queue.failed("d.mkv", "no video track found");
        queue.finished("b.mkv", (2_000_000_000, 500_000_000), 1800);
        let (title, body, kind) = queue.message().unwrap();
        assert_eq!(
            (title.as_str(), kind),
            ("avet: 2 videos done, 2 failed", "warning")
        );
        assert_eq!(
            body,
            "6.00 GB to 1.50 GB (25% of the source) in 1h30m\n\n\
             Failed:\nd.mkv: no video track found\n\n\
             Failed for now:\nc.mkv: no GPU\n\n\
             Done:\na.mkv\nb.mkv"
        );

        let mut failed = Queue::default();
        failed.failed("d.mkv", "no video track found");
        let (title, _, kind) = failed.message().unwrap();
        assert_eq!((title.as_str(), kind), ("avet: 1 video failed", "failure"));

        let mut refused = Queue::default();
        refused.refused.insert("p".into(), "no encoder".into());
        let (title, body, kind) = refused.message().unwrap();
        assert_eq!(
            (title.as_str(), body.as_str(), kind),
            (
                "avet: 1 profile has an error",
                "Videos wait until the encode.toml is fixed:\np: no encoder",
                "failure"
            )
        );
        refused.finished("a.mkv", (2, 1), 1);
        refused.waits("b.mkv", "no GPU");
        let left = |name: &str| Job {
            encode_toml: "/input/p/encode.toml".into(),
            source_file: name.into(),
            rel_dir: Default::default(),
            delivered: false,
        };
        refused.leave_out_gone(&[left("b.mkv")]);
        let (title, _, kind) = refused.message().unwrap();
        assert_eq!(
            (title.as_str(), kind),
            (
                "avet: 1 video done, 1 failed, 1 profile has an error",
                "warning"
            )
        );
        refused.leave_out_gone(&[]);
        let (title, _, kind) = refused.message().unwrap();
        assert_eq!((title.as_str(), kind), ("avet: 1 video done", "success"));
    }

    #[test]
    fn a_long_queue_is_cut_in_the_message() {
        let mut queue = Queue::default();
        for n in 0..LISTED + 3 {
            queue.finished(&format!("{n:02}.mkv"), (2, 1), 1);
        }
        let (title, body, _) = queue.message().unwrap();
        assert_eq!(title, "avet: 23 videos done");
        assert!(body.ends_with("19.mkv\nand 3 more"), "{body}");
    }

    #[test]
    fn a_failure_message_starts_with_the_cause_and_keeps_the_tools_output_below() {
        assert_eq!(failure_body("no video track found"), "no video track found");
        let reason = "ffmpeg remux failed (exit status: 234):\n[h264 @ 0x1] no frame!\n[matroska @ 0x2] Can't write packet with unknown timestamp\n[out#0/matroska @ 0x3] Error muxing a packet\n";
        assert_eq!(
            failure_body(reason),
            format!(
                "ffmpeg remux failed (exit status: 234): [matroska] Can't write packet with unknown timestamp\n\n{reason}"
            )
        );
    }
}
