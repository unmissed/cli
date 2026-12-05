//! HTTP agents for each kind of call the CLI makes.

use std::time::Duration;

use ureq::Agent;
use ureq::http::Response;

use crate::output::count;

/// The server pings a quiet stream every 15 seconds, so a longer silence means the connection
/// died without closing, like a laptop waking from sleep, and it's time to reconnect.
pub const STREAM_SILENCE: Duration = Duration::from_secs(45);

/// An agent that hands back every status, so the CLI can say what went wrong in plain words.
pub fn agent() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// For sending a sign-in's tokens: a redirect is an answer, never followed, so a token can't be
/// sent on to another address and a sign-in page can't pass for a success.
pub fn token_agent() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

pub fn stream_agent() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(STREAM_SILENCE))
        .build()
        .into()
}

/// The local app gets exactly what was asked for: no redirects followed elsewhere, no proxy in
/// between, and a deadline so a hung handler can't stop the webhooks behind it.
pub fn forwarding_agent() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}

/// The seconds a `429` asks to wait.
pub fn retry_after<B>(response: &Response<B>) -> Option<u64> {
    response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
}

pub fn too_many<B>(response: &Response<B>) -> String {
    match retry_after(response) {
        Some(seconds) => format!(
            "Too many requests. Wait {} and try again.",
            count(seconds.max(1), "second")
        ),
        None => "Too many requests. Wait a minute and try again.".to_owned(),
    }
}
