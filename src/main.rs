mod sse;

use std::io::BufReader;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use clap::{Parser, Subcommand};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Deserialize;
use ureq::Agent;
use ureq::http::{Request, StatusCode};

use crate::sse::Events;

/// Send the webhooks Unmissed receives to the app on your machine.
#[derive(Parser)]
#[command(name = "unmissed", version)]
struct Cli {
    /// Your Unmissed server, like https://hooks.example.com.
    #[arg(long, env = "UNMISSED_URL", global = true, hide_env_values = true)]
    server: Option<String>,
    /// A token from the CLI page of your Unmissed server.
    #[arg(long, env = "UNMISSED_TOKEN", global = true, hide_env_values = true)]
    token: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Send every new webhook a source receives to a URL on your machine.
    Listen {
        /// The source's name or number. Optional when you only have one.
        source: Option<String>,
        /// Where your app takes webhooks, like http://localhost:3000/webhooks.
        #[arg(long, short)]
        forward: String,
    },
    /// List your sources.
    Sources,
}

#[derive(Clone, Debug, Deserialize)]
struct Source {
    id: i64,
    name: String,
}

#[derive(Deserialize)]
struct Webhook {
    id: i64,
    method: String,
    headers: Vec<(String, String)>,
    body: String,
    rejection: Option<String>,
    duplicate_of: Option<i64>,
    created_at: String,
}

/// Headers that describe the connection to Unmissed rather than the webhook itself.
const SKIPPED_HEADERS: [&str; 9] = [
    "host",
    "content-length",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "te",
    "upgrade",
    "accept-encoding",
    "proxy-connection",
];

const MAX_RECONNECT_WAIT: Duration = Duration::from_secs(30);
const STREAM_SILENCE: Duration = Duration::from_secs(45);
const REMEMBER_HANDLED: Duration = Duration::from_secs(120);
/// Waits before each retry when the local app can't be reached, like while it restarts on save.
const LOCAL_RETRY_WAITS: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)];

fn main() -> ExitCode {
    let cli = Cli::parse();

    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    let server = cli
        .server
        .ok_or("Set UNMISSED_URL to your Unmissed server, like https://hooks.example.com.")?;
    let token = cli
        .token
        .ok_or("Set UNMISSED_TOKEN to a token from the CLI page of your Unmissed server.")?;
    let api = Api {
        server: server.trim_end_matches('/').to_owned(),
        token,
    };

    match cli.command {
        Command::Sources => {
            for source in api.sources()? {
                println!("{:>4}  {}", source.id, source.name);
            }
            Ok(())
        }
        Command::Listen { source, forward } => {
            let source = pick(&api.sources()?, source.as_deref())?;
            listen(&api, &source, &forward)
        }
    }
}

struct Api {
    server: String,
    token: String,
}

impl Api {
    fn get(&self, agent: &Agent, path: &str) -> Result<ureq::http::Response<ureq::Body>, Failure> {
        let url = format!("{}/api{path}", self.server);
        let response = agent
            .get(&url)
            .header("authorization", format!("Bearer {}", self.token))
            .header("accept", "application/json")
            .call()
            .map_err(|error| Failure::retry(format!("Couldn't reach {}: {error}", self.server)))?;

        match response.status() {
            StatusCode::UNAUTHORIZED => Err(Failure::permanent(
                "That token doesn't work. Create a new one on the CLI page. If you can't see that page, ask an admin to make you a member.",
            )),
            StatusCode::FORBIDDEN => Err(Failure::permanent(refusal(response))),
            StatusCode::NOT_FOUND => Err(Failure::permanent(format!(
                "{url} wasn't found. Is UNMISSED_URL your Unmissed server, and does the source still exist?"
            ))),
            status if !status.is_success() => Err(Failure::retry(format!("{} answered {status}.", self.server))),
            _ => Ok(response),
        }
    }

    fn sources(&self) -> Result<Vec<Source>, String> {
        let body = self
            .get(&agent(), "/sources")
            .map_err(|failure| failure.message)?
            .body_mut()
            .read_to_string()
            .map_err(|error| format!("Couldn't read the answer from {}: {error}", self.server))?;

        serde_json::from_str(&body).map_err(|error| format!("Unexpected answer from {}: {error}", self.server))
    }
}

/// The server's reason for turning the token's owner away, such as being a viewer.
fn refusal(mut response: ureq::http::Response<ureq::Body>) -> String {
    #[derive(Deserialize)]
    struct Refusal {
        message: String,
    }

    response
        .body_mut()
        .read_to_string()
        .ok()
        .and_then(|body| serde_json::from_str::<Refusal>(&body).ok())
        .map_or_else(
            || "Your Unmissed server turned this token away. Ask an admin to check your role.".to_owned(),
            |refusal| refusal.message,
        )
}

/// Why a request failed, and whether trying again could help.
struct Failure {
    message: String,
    permanent: bool,
}

impl Failure {
    fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: true,
        }
    }

    fn retry(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: false,
        }
    }
}

/// An agent that hands back every status, so the CLI can say what went wrong in plain words.
fn agent() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .build()
        .into()
}

/// The server pings a quiet stream every 15 seconds, so a longer silence means the connection
/// died without closing, like a laptop waking from sleep, and it's time to reconnect.
fn stream_agent() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(STREAM_SILENCE))
        .build()
        .into()
}

/// The local app gets exactly what was asked for: no redirects followed elsewhere, no proxy in
/// between, and a deadline so a hung handler can't stop the webhooks behind it.
fn forwarding_agent() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn pick(sources: &[Source], wanted: Option<&str>) -> Result<Source, String> {
    let names = || {
        sources
            .iter()
            .map(|source| format!("  {:>4}  {}", source.id, source.name))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let Some(wanted) = wanted else {
        return match sources {
            [] => Err("You don't have any sources yet. Add one in Unmissed first.".into()),
            [only] => Ok(only.clone()),
            _ => Err(format!("Which source? Pass its name or number:\n{}", names())),
        };
    };

    sources
        .iter()
        .find(|source| source.id.to_string() == wanted)
        .or_else(|| sources.iter().find(|source| source.name.eq_ignore_ascii_case(wanted)))
        .cloned()
        .ok_or_else(|| format!("No source called {wanted}. Your sources:\n{}", names()))
}

fn listen(api: &Api, source: &Source, forward: &str) -> Result<(), String> {
    let stream_agent = stream_agent();
    let forward_agent = forwarding_agent();
    // Without tz data, or with a bad TZDIR, times fall back to UTC rather than stopping the CLI.
    let zone = TimeZone::try_system().ok();
    let mut after: Option<i64> = None;
    // A reconnect sends the last few seconds again, in case one committed while disconnected.
    let mut handled: Vec<(i64, Instant)> = Vec::new();
    let mut wait = Duration::from_secs(1);

    loop {
        let path = match after {
            Some(after) => format!("/sources/{}/stream?after={after}", source.id),
            None => format!("/sources/{}/stream", source.id),
        };
        let connected = Instant::now();

        let problem = match api.get(&stream_agent, &path) {
            Ok(response) if !is_event_stream(&response) => {
                return Err(format!(
                    "{} didn't answer with a webhook stream. Is UNMISSED_URL your Unmissed server?",
                    api.server
                ));
            }
            Ok(mut response) => {
                let events = Events::new(BufReader::new(response.body_mut().as_reader()));

                for event in events {
                    let Ok(event) = event else { break };

                    match event.name.as_str() {
                        "ready" if after.is_none() => {
                            after = event.data.parse().ok();
                            println!(
                                "Listening to {}. New webhooks go to {forward}. Press Ctrl+C to stop.",
                                source.name
                            );
                        }
                        "webhook" => match serde_json::from_str::<Webhook>(&event.data) {
                            Ok(webhook) => {
                                handled.retain(|(_, at)| at.elapsed() < REMEMBER_HANDLED);
                                if handled.iter().any(|(id, _)| *id == webhook.id) {
                                    continue;
                                }
                                handled.push((webhook.id, Instant::now()));
                                // A webhook that committed late has a lower id, and mustn't move
                                // the resume point back.
                                after = after.max(Some(webhook.id));
                                println!(
                                    "{}",
                                    deliver(&forward_agent, forward, &webhook, zone.as_ref(), &LOCAL_RETRY_WAITS)
                                );
                            }
                            Err(error) => eprintln!("Skipped a webhook the CLI couldn't read: {error}"),
                        },
                        _ => {}
                    }
                }

                format!("Lost the connection to {}.", api.server)
            }
            // A revoked token or a deleted source won't fix itself, so there's no point retrying...
            Err(failure) if failure.permanent || after.is_none() => return Err(failure.message),
            Err(failure) => failure.message,
        };

        if connected.elapsed() > MAX_RECONNECT_WAIT {
            wait = Duration::from_secs(1);
        }
        eprintln!("{problem} Trying again in {}s...", wait.as_secs());
        thread::sleep(wait);
        wait = (wait * 2).min(MAX_RECONNECT_WAIT);
    }
}

fn is_event_stream(response: &ureq::http::Response<ureq::Body>) -> bool {
    response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// Headers to leave out when forwarding: the connection ones, and any the sender's `Connection`
/// header named, since they were about the sender's hop, not the webhook.
fn skipped(headers: &[(String, String)]) -> Vec<String> {
    let named = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
        .flat_map(|(_, value)| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty());

    SKIPPED_HEADERS
        .iter()
        .map(|name| (*name).to_owned())
        .chain(named)
        .collect()
}

/// The time of day a webhook arrived, in the local `zone`. The server sends UTC, which rarely
/// matches the clock of whoever is watching, so it's labelled when there's no local zone to use.
/// An unreadable time is shown as it came.
fn arrived_at(created_at: &str, zone: Option<&TimeZone>) -> String {
    let Ok(at) = created_at.parse::<Timestamp>() else {
        return created_at.to_owned();
    };

    match zone {
        Some(zone) => at.to_zoned_datetime(zone.clone()).strftime("%H:%M:%S").to_string(),
        None => format!("{} UTC", at.strftime("%H:%M:%S")),
    }
}

/// Sends one webhook to the local app, and describes how it went in one line.
///
/// When the app refuses the connection the webhook never arrived, so it's tried again after each
/// of `waits`. Any answer, even a 500, is the app's and is shown once: sending it again would only
/// repeat the bug being debugged. A timeout isn't retried either, since the app may have it.
fn deliver(agent: &Agent, forward: &str, webhook: &Webhook, zone: Option<&TimeZone>, waits: &[Duration]) -> String {
    let time = arrived_at(&webhook.created_at, zone);
    let label = format!("{time}  {} #{}", webhook.method, webhook.id);

    if let Some(rejection) = &webhook.rejection {
        return format!("{label}  skipped: {rejection}");
    }
    if let Some(original) = webhook.duplicate_of {
        return format!("{label}  skipped: a copy of #{original}");
    }

    let body = match STANDARD.decode(&webhook.body) {
        Ok(body) => body,
        Err(error) => return format!("{label}  skipped: couldn't read the body ({error})"),
    };
    let skipped = skipped(&webhook.headers);

    let mut retries = 0;
    loop {
        let mut request = Request::builder().method(webhook.method.as_str()).uri(forward);
        for (name, value) in &webhook.headers {
            if !skipped.contains(&name.to_ascii_lowercase()) {
                request = request.header(name, value);
            }
        }
        let request = match request.body(body.clone()) {
            Ok(request) => request,
            Err(error) => return format!("{label}  skipped: {error}"),
        };

        let started = Instant::now();
        let error = match agent.run(request) {
            Ok(response) => {
                let after = match retries {
                    0 => String::new(),
                    1 => "  (after 1 retry)".to_owned(),
                    retries => format!("  (after {retries} retries)"),
                };
                return format!(
                    "{label}  → {}  {} ms{after}",
                    response.status(),
                    started.elapsed().as_millis()
                );
            }
            Err(error) => error,
        };

        let Some(wait) = waits.get(retries).filter(|_| unreachable(&error)) else {
            return if retries == 0 {
                format!("{label}  → couldn't reach {forward}: {error}")
            } else {
                format!("{label}  → couldn't reach {forward}, gave up after {retries} retries")
            };
        };
        if retries == 0 {
            println!("{label}  → couldn't reach {forward}: {error}, retrying…");
        }
        thread::sleep(*wait);
        retries += 1;
    }
}

/// Whether the request never reached the app, so sending it again can't make it run twice.
fn unreachable(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => true,
        ureq::Error::Io(error) => matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::NotConnected
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources() -> Vec<Source> {
        vec![
            Source {
                id: 1,
                name: "Stripe".into(),
            },
            Source {
                id: 2,
                name: "GitHub".into(),
            },
        ]
    }

    #[test]
    fn picks_a_source_by_number_or_name() {
        assert_eq!(pick(&sources(), Some("2")).unwrap().name, "GitHub");
        assert_eq!(pick(&sources(), Some("stripe")).unwrap().id, 1);
        assert!(pick(&sources(), Some("Shopify")).unwrap_err().contains("GitHub"));
    }

    #[test]
    fn picks_the_only_source_when_none_is_named() {
        assert_eq!(pick(&sources()[..1], None).unwrap().id, 1);
        assert!(pick(&sources(), None).unwrap_err().starts_with("Which source?"));
        assert!(pick(&[], None).is_err());
    }

    fn webhook() -> Webhook {
        Webhook {
            id: 7,
            method: "POST".into(),
            headers: vec![
                ("Connection".into(), "close, X-Hop".into()),
                ("X-Hop".into(), "1".into()),
                ("X-Kept".into(), "1".into()),
            ],
            body: STANDARD.encode("{}"),
            rejection: None,
            duplicate_of: None,
            created_at: "2026-12-04T12:03:11Z".into(),
        }
    }

    const NO_WAIT: [Duration; 2] = [Duration::ZERO, Duration::ZERO];

    #[test]
    fn shows_when_a_webhook_arrived_in_the_local_time_zone() {
        use jiff::tz::Offset;

        let india = TimeZone::fixed(Offset::from_seconds(5 * 3600 + 30 * 60).unwrap());
        let new_york = TimeZone::fixed(Offset::constant(-5));

        assert_eq!(arrived_at("2026-12-04T12:03:11Z", Some(&india)), "17:33:11");
        assert_eq!(arrived_at("2026-12-04T02:03:11.482913Z", Some(&new_york)), "21:03:11");
        assert_eq!(arrived_at("yesterday", Some(&TimeZone::UTC)), "yesterday");
    }

    #[test]
    fn labels_the_time_utc_when_the_local_time_zone_is_unknown() {
        assert_eq!(arrived_at("2026-12-04T12:03:11Z", None), "12:03:11 UTC");
        assert_eq!(arrived_at("2026-12-04T23:59:59.9Z", None), "23:59:59 UTC");
        assert_eq!(arrived_at("yesterday", None), "yesterday");
    }

    #[test]
    fn leaves_out_headers_the_connection_header_names() {
        let skipped = skipped(&webhook().headers);
        assert!(skipped.contains(&"x-hop".to_owned()));
        assert!(skipped.contains(&"connection".to_owned()));
        assert!(!skipped.contains(&"x-kept".to_owned()));
    }

    #[test]
    fn retries_an_app_that_cant_be_reached_then_gives_up() {
        // A port nothing listens on.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let line = deliver(
            &forwarding_agent(),
            &format!("http://127.0.0.1:{port}/"),
            &webhook(),
            Some(&TimeZone::UTC),
            &NO_WAIT,
        );
        assert!(line.starts_with("12:03:11  POST #7"), "{line}");
        assert!(line.ends_with("gave up after 2 retries"), "{line}");
    }

    #[test]
    fn shows_an_error_answer_once() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0; 4096];
            let read = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..read]).to_ascii_lowercase();
            stream
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .unwrap();
            request
        });

        let line = deliver(
            &forwarding_agent(),
            &format!("http://127.0.0.1:{port}/"),
            &webhook(),
            None,
            &NO_WAIT,
        );
        let request = server.join().unwrap();

        // Only one request was taken, so a retry would have ended in "gave up".
        assert!(line.starts_with("12:03:11 UTC  POST #7"), "{line}");
        assert!(line.contains("→ 500"), "{line}");
        assert!(request.contains("x-kept: 1"));
        assert!(!request.contains("x-hop"));
    }
}
