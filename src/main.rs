mod sse;

use std::io::BufReader;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use clap::{Parser, Subcommand};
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
                "That token doesn't work. Create a new one on the CLI page.",
            )),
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
    let stream_agent = agent();
    let forward_agent = forwarding_agent();
    let mut after: Option<i64> = None;
    let mut wait = Duration::from_secs(1);

    loop {
        let path = match after {
            Some(after) => format!("/sources/{}/stream?after={after}", source.id),
            None => format!("/sources/{}/stream", source.id),
        };
        let connected = Instant::now();

        let problem = match api.get(&stream_agent, &path) {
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
                                after = Some(webhook.id);
                                println!("{}", deliver(&forward_agent, forward, &webhook));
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

/// Sends one webhook to the local app, and describes how it went in one line.
fn deliver(agent: &Agent, forward: &str, webhook: &Webhook) -> String {
    let time = webhook.created_at.get(11..19).unwrap_or_default();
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

    let mut request = Request::builder().method(webhook.method.as_str()).uri(forward);
    for (name, value) in &webhook.headers {
        if !SKIPPED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            request = request.header(name, value);
        }
    }
    let request = match request.body(body) {
        Ok(request) => request,
        Err(error) => return format!("{label}  skipped: {error}"),
    };

    let started = Instant::now();
    match agent.run(request) {
        Ok(response) => format!("{label}  → {}  {} ms", response.status(), started.elapsed().as_millis()),
        Err(error) => format!("{label}  → couldn't reach {forward}: {error}"),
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
}
