use std::sync::OnceLock;
use std::time::Duration;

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

pub fn finished(name: &str, summary: &str) {
    send(format!("avet: {name} is done"), summary, "success");
}

pub fn failed(name: &str, reason: &str) {
    send(
        format!("avet: {name} failed"),
        &failure_body(reason),
        "failure",
    );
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
        tracing::warn!("could not send the notification to NOTIFY_URL: {e}");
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
