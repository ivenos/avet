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
mod tests;
