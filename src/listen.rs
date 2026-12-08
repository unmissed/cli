//! `unmissed listen`: every new webhook a source receives, sent to the app on this computer.

use std::io::BufReader;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Deserialize;
use ureq::Agent;
use ureq::http::Request;

use crate::api::{Api, Call};
use crate::auth::now;
use crate::sse::Events;
use crate::{http, ids};

#[derive(Clone, Debug, Deserialize)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub signature_scheme: Option<String>,
    pub signature_header: Option<String>,
    /// A check is picked but no secret is saved, so every webhook gets through.
    #[serde(default)]
    pub signatures_unchecked: bool,
}

impl Source {
    /// The header a Supabase source's secret comes in.
    fn secret_header(&self) -> Option<&str> {
        self.signature_header
            .as_deref()
            .filter(|_| self.signature_scheme.as_deref() == Some("supabase"))
    }
}

/// What the server stores and streams in place of a Supabase source's secret, so the secret never
/// leaves it. Its own deliveries put the secret back, and `listen` does the same with `--secret`.
const HIDDEN: &str = "hidden";

const SECRET_HINT: &str =
    "Supabase webhooks need your secret to reach your app. Run it again with --secret <your Supabase webhook secret>.";

#[derive(Clone, Deserialize)]
struct Webhook {
    id: String,
    method: String,
    headers: Vec<(String, String)>,
    body: String,
    rejection: Option<String>,
    duplicate_of: Option<String>,
    created_at: String,
    /// Where to pick up once this webhook is handled. Older servers don't send it, and current
    /// ones send none while catching up after `after`.
    cursor: Option<String>,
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
const REMEMBER_HANDLED: Duration = Duration::from_secs(120);
/// A cursor grows with the transactions open on the server, and a URL only carries so much.
const MAX_CURSOR: usize = 4096;
/// Waits before each retry when the local app can't be reached, like while it restarts on save.
const LOCAL_RETRY_WAITS: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)];
/// How long the source's settings are used before they're read again, so a secret removed from
/// the source stops being added within about a minute.
const REREAD_SOURCE: Duration = Duration::from_secs(60);
/// How long after a read of the source's settings that didn't work to try again.
const REREAD_RETRY: Duration = Duration::from_secs(5);

pub fn run(api: &Api, wanted: Option<&str>, forward: &str, secret: Option<&str>) -> Result<(), String> {
    let sources = sources(api)?;
    let source = pick(&sources, wanted)?;

    listen(api, &source, forward, secret)
}

/// The sources' IDs and names.
pub fn sources(api: &Api) -> Result<Vec<Source>, String> {
    let list = match api.send(&Call::get("/api/v1/sources")) {
        Ok(list) => list,
        Err(failure) if failure.status == Some(404) => {
            return Err(format!(
                "{} has no Unmissed API. Check the address, or update the server: https://unmissed.dev/docs/upgrade",
                api.server
            ));
        }
        Err(failure) => return Err(failure.message),
    };
    serde_json::from_value(list).map_err(|_| {
        format!(
            "{} didn't answer like an Unmissed server. Check the address.",
            api.server
        )
    })
}

pub fn pick(sources: &[Source], wanted: Option<&str>) -> Result<Source, String> {
    let names = || {
        sources
            .iter()
            .map(|source| {
                format!(
                    "  {}  {}",
                    crate::output::clean(&source.id),
                    crate::output::clean(&source.name)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let Some(wanted) = wanted else {
        return match sources {
            [] => Err("You don't have any sources yet. Add one with `unmissed sources create`.".into()),
            [only] => Ok(only.clone()),
            _ => Err(format!("Which source? Pass its name or ID:\n{}", names())),
        };
    };
    if ids::is_any(wanted) {
        ids::check(wanted, ids::SOURCE)?;
    }

    sources
        .iter()
        .find(|source| source.id == wanted)
        .or_else(|| sources.iter().find(|source| source.name.eq_ignore_ascii_case(wanted)))
        .cloned()
        .ok_or_else(|| match sources {
            [] => format!("No source called {wanted}. You don't have any sources yet."),
            _ => format!("No source called {wanted}. Your sources:\n{}", names()),
        })
}

/// A source's settings while `listen` runs. Someone may remove the secret or change the check
/// meanwhile, and then the CLI must stop adding the secret.
struct Settings {
    source: Source,
    read_at: Instant,
    /// Whether the last read worked. Until one does, the CLI adds no secret.
    read: bool,
    /// Whether the source was ever unchecked while this ran. A webhook from then may still be on
    /// its way, and nothing checked it, so the CLI adds no secret until it's run again.
    unchecked: bool,
}

impl Settings {
    fn new(source: &Source) -> Self {
        Self {
            source: source.clone(),
            read_at: Instant::now(),
            read: true,
            unchecked: source.signatures_unchecked,
        }
    }

    /// Whether it's time to read the settings again: after `every`, or a few seconds after a read
    /// that didn't work, so a server that doesn't answer doesn't slow every webhook.
    fn due(&self, every: Duration) -> bool {
        let wait = if self.read { every } else { every.min(REREAD_RETRY) };
        self.read_at.elapsed() >= wait
    }

    fn reread(&mut self, api: &Api) {
        let fresh = api
            .send(&Call::get(format!("/api/v1/sources/{}", self.source.id)))
            .ok()
            .and_then(|source| serde_json::from_value::<Source>(source).ok())
            .filter(|fresh| fresh.id == self.source.id);
        self.read = fresh.is_some();
        if let Some(fresh) = fresh {
            self.unchecked |= fresh.signatures_unchecked;
            self.source = fresh;
        }
        self.read_at = Instant::now();
    }

    /// The secret to put back in a webhook, if any, and what to say when it's left hidden.
    fn secret<'a>(&self, server: &str, secret: Option<&'a str>) -> (Option<&'a str>, String) {
        // Nothing checked an unchecked source's webhooks, so anyone could have sent them. Like the
        // server's own deliveries, the CLI doesn't add a secret that would let them past the app.
        if self.unchecked {
            (
                None,
                format!(
                    "This source has no secret saved, so Unmissed can't check its webhooks and the CLI won't add your secret. Save it with `unmissed sources update {} --signing-secret -`, then run this again.",
                    crate::output::clean(&self.source.id)
                ),
            )
        } else if !self.read {
            (
                None,
                format!(
                    "Couldn't read this source's settings from {server}, so the CLI left out your secret. It tries again in a few seconds."
                ),
            )
        } else {
            (secret, SECRET_HINT.to_owned())
        }
    }
}

fn listen(api: &Api, source: &Source, forward: &str, secret: Option<&str>) -> Result<(), String> {
    listen_rereading(api, source, forward, secret, REREAD_SOURCE)
}

/// Like [`listen`], reading the source's settings again on each reconnect, and before a webhook
/// when they were last read longer than `reread_every` ago. Only with a secret to add, since
/// they matter only for that.
fn listen_rereading(
    api: &Api,
    source: &Source,
    forward: &str,
    given_secret: Option<&str>,
    reread_every: Duration,
) -> Result<(), String> {
    let mut settings = Settings::new(source);
    let mut first = true;
    let mut hinted: Option<String> = None;
    let stream_agent = http::stream_agent();
    let forward_agent = http::forwarding_agent();
    // Without tz data, or with a bad TZDIR, times fall back to UTC rather than stopping the CLI.
    let zone = TimeZone::try_system().ok();
    // Picks up exactly where the stream left off, on a server that gives one out.
    let mut cursor: Option<String> = None;
    // The highest webhook ID seen, or where the stream started before one arrives. Servers that
    // ignore `cursor`, like older ones, pick up from here.
    let mut after: Option<String> = None;
    // Resuming with `after` sends the last minute again, in case one committed while disconnected.
    let mut handled: Vec<(String, Instant)> = Vec::new();
    let mut wait = Duration::from_secs(1);

    loop {
        if !first && given_secret.is_some() {
            settings.reread(api);
        }
        first = false;
        let source = settings.source.clone();
        let call = Call::get(format!("/api/v1/sources/{}/stream", source.id))
            .query("cursor", cursor.as_deref())
            .query("after", after.as_deref())
            .about(format!("source {}", source.name));
        let connected = Instant::now();

        let problem = match api.response_until(&stream_agent, &call) {
            Ok((response, _)) if !is_event_stream(&response) => {
                return Err(format!(
                    "{} didn't answer with a webhook stream. Is it your Unmissed server?",
                    api.server
                ));
            }
            Ok((mut response, expires_at)) => {
                let events = Events::new(BufReader::new(response.body_mut().as_reader()));

                for event in events {
                    let Ok(event) = event else { break };

                    match event.name.as_str() {
                        "ready" if after.is_none() => {
                            // Not a real webhook but a mark for where the stream started, which
                            // sorts below every webhook it sends.
                            after = Some(event.data).filter(|id| ids::check(id, ids::WEBHOOK).is_ok());
                            println!(
                                "Listening to {}. New webhooks go to {forward}. Press Ctrl+C to stop.",
                                crate::output::clean(&source.name)
                            );
                        }
                        "webhook" => match serde_json::from_str::<Webhook>(&event.data) {
                            Ok(mut webhook) => {
                                // A catch-up after `after` sends no cursor, so the last one holds.
                                // One too long to send back is dropped rather than kept, since an
                                // older one would send everything since again.
                                if let Some(next) = webhook.cursor.take() {
                                    cursor = Some(next).filter(|next| next.len() <= MAX_CURSOR);
                                }
                                handled.retain(|(_, at)| at.elapsed() < REMEMBER_HANDLED);
                                if handled.iter().any(|(id, _)| *id == webhook.id) {
                                    continue;
                                }
                                handled.push((webhook.id.clone(), Instant::now()));
                                // A webhook that committed late has a lower ID, and mustn't move
                                // the resume point back. Webhook IDs sort as plain text.
                                after = after.max(Some(webhook.id.clone()));
                                if given_secret.is_some() && settings.due(reread_every) {
                                    settings.reread(api);
                                }
                                let (secret, hint) = settings.secret(&api.server, given_secret);
                                let still_hidden = settings
                                    .source
                                    .secret_header()
                                    .is_some_and(|header| restore_secret(&mut webhook, header, secret));
                                println!(
                                    "{}",
                                    deliver(&forward_agent, forward, &webhook, zone.as_ref(), &LOCAL_RETRY_WAITS)
                                );
                                if still_hidden && hinted.as_ref() != Some(&hint) {
                                    eprintln!("{hint}");
                                    hinted = Some(hint);
                                }
                            }
                            Err(error) => eprintln!("Skipped a webhook the CLI couldn't read: {error}"),
                        },
                        _ => {}
                    }
                }

                // The server ends a stream when its access token expires. Picking up with a
                // renewed one is routine, so it happens straight away and without a word.
                if expired(expires_at) {
                    continue;
                }
                format!("Lost the connection to {}.", api.server)
            }
            // The server turns down a cursor it can't use anymore, like one from before its
            // database was restored. `after` still picks up close by, so that happens quietly.
            Err(failure) if failure.status == Some(422) && cursor.is_some() => {
                cursor = None;
                continue;
            }
            // A revoked token or a deleted source won't fix itself, so there's no point retrying...
            Err(failure) if failure.permanent() || after.is_none() => return Err(failure.message),
            Err(failure) => {
                if let Some(seconds) = failure.retry_after {
                    wait = wait.max(Duration::from_secs(seconds));
                }
                failure.message
            }
        };

        if connected.elapsed() > MAX_RECONNECT_WAIT {
            wait = Duration::from_secs(1);
        }
        eprintln!("{problem} Trying again in {}s...", wait.as_secs());
        thread::sleep(wait);
        wait = (wait * 2).min(MAX_RECONNECT_WAIT);
    }
}

/// Puts `secret` back in `header`, where the server hid it, on a webhook that will be forwarded.
/// Says whether the header is still hidden because no secret was given.
fn restore_secret(webhook: &mut Webhook, header: &str, secret: Option<&str>) -> bool {
    if webhook.rejection.is_some() || webhook.duplicate_of.is_some() {
        return false;
    }
    let mut still_hidden = false;
    for (name, value) in &mut webhook.headers {
        if name.eq_ignore_ascii_case(header) && value == HIDDEN {
            match secret {
                Some(secret) => secret.clone_into(value),
                None => still_hidden = true,
            }
        }
    }
    still_hidden
}

/// Whether a token that expired at `expires_at` has run out, or nearly has.
fn expired(expires_at: Option<i64>) -> bool {
    expires_at.is_some_and(|at| at - now() <= 60)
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
        return crate::output::clean(created_at);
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
    let label = format!(
        "{time}  {} {}",
        crate::output::clean(&webhook.method),
        crate::output::clean(&webhook.id)
    );

    if let Some(rejection) = &webhook.rejection {
        return format!("{label}  skipped: {}", crate::output::clean(rejection));
    }
    if let Some(original) = &webhook.duplicate_of {
        return format!("{label}  skipped: a copy of {}", crate::output::clean(original));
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
            if let Some(problem) = http::certificate_problem(forward, &error) {
                return format!("{label}  → {problem}");
            }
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
    use serde_json::json;

    use super::*;
    use crate::api::Auth;
    use crate::test_server::{PrivateCa, Reply, TestServer};

    const STRIPE: &str = "src_01m8qtdwp0f6z8p94yf18m8tf0";
    const GITHUB: &str = "src_01m8qtdwp0f6z8p94yf18m8tf1";
    const WEBHOOK: &str = "wh_01m8tg8fsmeegv9dm2v41zzgs0";

    fn source(id: &str, name: &str) -> Source {
        Source {
            id: id.into(),
            name: name.into(),
            signature_scheme: None,
            signature_header: None,
            signatures_unchecked: false,
        }
    }

    fn sources() -> Vec<Source> {
        vec![source(STRIPE, "Stripe"), source(GITHUB, "GitHub")]
    }

    #[test]
    fn picks_a_source_by_id_or_name() {
        assert_eq!(pick(&sources(), Some(GITHUB)).unwrap().name, "GitHub");
        assert_eq!(pick(&sources(), Some("stripe")).unwrap().id, STRIPE);
        assert!(pick(&sources(), Some("Shopify")).unwrap_err().contains("GitHub"));
        assert_eq!(
            pick(&sources(), Some(WEBHOOK)).unwrap_err(),
            "That's a webhook ID. Pass a source ID, like src_…"
        );
    }

    #[test]
    fn picks_the_only_source_when_none_is_named() {
        assert_eq!(pick(&sources()[..1], None).unwrap().id, STRIPE);
        assert!(pick(&sources(), None).unwrap_err().starts_with("Which source?"));
        assert!(pick(&[], None).is_err());
    }

    #[test]
    fn says_to_update_a_server_from_before_prefixed_ids() {
        let numbered =
            TestServer::start(|_| Reply::json(200, json!([{"id": 1, "name": "Stripe", "receiving_url": null}])));
        let before_v1 = TestServer::start(|request| match request.path.as_str() {
            "/api/sources" => Reply::json(200, json!([{"id": 1, "name": "Stripe"}])),
            _ => Reply::json(404, json!({"message": "Not Found"})),
        });
        let current =
            TestServer::start(|_| Reply::json(200, json!([{"id": STRIPE, "name": "Stripe", "receiving_url": null}])));
        let api = |server: &TestServer| Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        };

        assert_eq!(super::sources(&api(&numbered)).unwrap_err(), crate::api::OLDER_SERVER);
        assert!(super::sources(&api(&before_v1)).unwrap_err().ends_with(
            "has no Unmissed API. Check the address, or update the server: https://unmissed.dev/docs/upgrade"
        ));
        assert_eq!(super::sources(&api(&current)).unwrap()[0].id, STRIPE);
    }

    #[test]
    fn a_stream_ending_with_its_token_reconnects_quietly() {
        let renewals = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let renewed = renewals.clone();
        let server = TestServer::start(move |request| match request.path.as_str() {
            "/oauth/token" => {
                let n = renewed.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                Reply::json(
                    200,
                    json!({"access_token": format!("unm_at_{n}"), "refresh_token": format!("unm_rt_{n}"), "expires_in": 30}),
                )
            }
            // The first stream ends as its token runs out. The second, when the source is gone.
            _ if request.query.contains_key("after") => Reply::json(404, json!({"message": "Not Found"})),
            _ => Reply {
                status: 200,
                headers: vec![("content-type".into(), "text/event-stream".into())],
                body: format!("event: ready\ndata: {WEBHOOK}\n\n"),
            },
        });
        let (_dir, store) = crate::auth::test_store_with(crate::auth::test_sign_in(&server.url, now() - 10));
        let api = Api {
            server: server.url.clone(),
            auth: Auth::SignIn(store),
        };
        let started = Instant::now();

        let error = listen(&api, &source(STRIPE, "Stripe"), "http://127.0.0.1:9/webhooks", None).unwrap_err();

        assert_eq!(error, "There's no source Stripe. It may have been deleted.");
        let streams = server.requests_to(&format!("/api/v1/sources/{STRIPE}/stream"));
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].bearer(), Some("unm_at_1"));
        assert_eq!(streams[1].bearer(), Some("unm_at_2"));
        // With no secret to add, the source's settings aren't read again.
        assert!(server.requests_to(&format!("/api/v1/sources/{STRIPE}")).is_empty());
        assert_eq!(streams[1].query["after"], WEBHOOK);
        // A noisy reconnect waits a second first.
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    }

    #[test]
    fn reads_the_source_again_once_its_settings_are_old() {
        // The secret was removed after the CLI first read the source.
        let server = TestServer::start(|request| match request.path.as_str() {
            path if path == format!("/api/v1/sources/{STRIPE}") => Reply::json(
                200,
                json!({"id": STRIPE, "name": "Orders", "signature_scheme": "supabase", "signature_header": "x-webhook-secret", "signatures_unchecked": true}),
            ),
            _ if request.query.contains_key("after") => Reply::json(404, json!({"message": "Not Found"})),
            _ => {
                let webhook = json!({"id": WEBHOOK, "method": "POST", "headers": [["X-Webhook-Secret", "hidden"]], "body": "e30=", "rejection": null, "duplicate_of": null, "created_at": "2026-12-04T12:03:11Z"});
                Reply {
                    status: 200,
                    headers: vec![("content-type".into(), "text/event-stream".into())],
                    body: format!("event: ready\ndata: {WEBHOOK}\n\nevent: webhook\ndata: {webhook}\n\n"),
                }
            }
        });
        let api = Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        };
        let mut orders = source(STRIPE, "Orders");
        orders.signature_scheme = Some("supabase".into());
        orders.signature_header = Some("x-webhook-secret".into());
        let secret = |reread_every| {
            let app = TestServer::start(|_| Reply::json(200, json!({})));
            listen_rereading(&api, &orders, &app.url, Some("s3cret"), reread_every).unwrap_err();
            let requests = app.requests.lock().unwrap();
            requests[0].headers["x-webhook-secret"].clone()
        };

        assert_eq!(secret(Duration::from_secs(3600)), "s3cret");
        assert_eq!(secret(Duration::ZERO), "hidden");
    }

    fn supabase(unchecked: bool) -> Reply {
        Reply::json(
            200,
            json!({"id": STRIPE, "name": "Orders", "signature_scheme": "supabase", "signature_header": "x-webhook-secret", "signatures_unchecked": unchecked}),
        )
    }

    #[test]
    fn adds_no_secret_while_the_settings_cant_be_read() {
        let answers = std::sync::Arc::new(std::sync::Mutex::new(vec![
            supabase(false),
            Reply::json(429, json!({"message": "Too many requests."})),
        ]));
        let server = TestServer::start(move |_| answers.lock().unwrap().pop().unwrap());
        let api = Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        };
        let mut orders = source(STRIPE, "Orders");
        orders.signature_scheme = Some("supabase".into());
        orders.signature_header = Some("x-webhook-secret".into());
        let mut settings = Settings::new(&orders);

        settings.reread(&api);
        let (secret, hint) = settings.secret(&api.server, Some("s3cret"));
        assert_eq!(secret, None);
        assert_eq!(
            hint,
            format!(
                "Couldn't read this source's settings from {}, so the CLI left out your secret. It tries again in a few seconds.",
                server.url
            )
        );
        // Tried again sooner than usual.
        assert!(!settings.due(Duration::from_secs(3600)));
        settings.read_at -= REREAD_RETRY;
        assert!(settings.due(Duration::from_secs(3600)));

        settings.reread(&api);
        assert_eq!(settings.secret(&api.server, Some("s3cret")).0, Some("s3cret"));
    }

    #[test]
    fn adds_no_secret_again_once_the_source_was_unchecked() {
        // Unchecked, then a secret saved again.
        let answers = std::sync::Arc::new(std::sync::Mutex::new(vec![supabase(false), supabase(true)]));
        let server = TestServer::start(move |_| answers.lock().unwrap().pop().unwrap());
        let api = Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        };
        let mut orders = source(STRIPE, "Orders");
        orders.signature_scheme = Some("supabase".into());
        orders.signature_header = Some("x-webhook-secret".into());
        let mut settings = Settings::new(&orders);
        assert_eq!(settings.secret(&api.server, Some("s3cret")).0, Some("s3cret"));

        settings.reread(&api);
        settings.reread(&api);

        assert!(!settings.source.signatures_unchecked);
        let (secret, hint) = settings.secret(&api.server, Some("s3cret"));
        assert_eq!(secret, None);
        assert!(hint.ends_with("--signing-secret -`, then run this again."), "{hint}");
    }

    #[test]
    fn only_a_token_about_to_run_out_counts_as_expired() {
        assert!(expired(Some(now() - 5)));
        assert!(expired(Some(now() + 30)));
        assert!(!expired(Some(now() + 600)));
        // An API token doesn't expire, so a dropped stream is worth mentioning.
        assert!(!expired(None));
    }

    fn webhook() -> Webhook {
        Webhook {
            id: WEBHOOK.into(),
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
            cursor: None,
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
    fn only_a_supabase_source_has_a_secret_header() {
        let mut supabase = source(STRIPE, "Orders");
        supabase.signature_header = Some("x-webhook-secret".into());
        assert_eq!(supabase.secret_header(), None);
        supabase.signature_scheme = Some("supabase".into());
        assert_eq!(supabase.secret_header(), Some("x-webhook-secret"));
        supabase.signature_scheme = Some("github".into());
        assert_eq!(supabase.secret_header(), None);
    }

    #[test]
    fn puts_the_secret_back_only_where_the_server_hid_it() {
        let mut hidden = webhook();
        hidden.headers.push(("X-Webhook-Secret".into(), HIDDEN.into()));
        hidden.headers.push(("X-Other".into(), HIDDEN.into()));

        let mut restored = hidden.headers.clone();
        restored[3].1 = "s3cret".into();
        let mut with_secret = hidden.clone();
        assert!(!restore_secret(&mut with_secret, "x-webhook-secret", Some("s3cret")));
        assert_eq!(with_secret.headers, restored);

        let mut without = hidden.clone();
        assert!(restore_secret(&mut without, "x-webhook-secret", None));
        assert_eq!(without.headers, hidden.headers);

        // The sender's own value was never hidden, so it's left as it came.
        let mut sent = webhook();
        sent.headers.push(("x-webhook-secret".into(), "theirs".into()));
        assert!(!restore_secret(&mut sent, "x-webhook-secret", Some("s3cret")));
        assert_eq!(sent.headers[3].1, "theirs");

        // A rejected webhook isn't forwarded, so it needs no secret and no hint.
        let mut rejected = hidden.clone();
        rejected.rejection = Some("The secret header doesn't match.".into());
        assert!(!restore_secret(&mut rejected, "x-webhook-secret", None));
    }

    #[test]
    fn skips_a_copy_and_names_the_original() {
        let mut copy = webhook();
        copy.id = "wh_01m8tg8fsmeegv9dm2v41zzgs1".into();
        copy.duplicate_of = Some(WEBHOOK.into());

        let line = deliver(&http::forwarding_agent(), "http://127.0.0.1:9/", &copy, None, &NO_WAIT);

        assert_eq!(
            line,
            format!("12:03:11 UTC  POST wh_01m8tg8fsmeegv9dm2v41zzgs1  skipped: a copy of {WEBHOOK}")
        );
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
            &http::forwarding_agent(),
            &format!("http://127.0.0.1:{port}/"),
            &webhook(),
            Some(&TimeZone::UTC),
            &NO_WAIT,
        );
        assert!(line.starts_with(&format!("12:03:11  POST {WEBHOOK}")), "{line}");
        assert!(line.ends_with("gave up after 2 retries"), "{line}");
    }

    #[test]
    fn says_how_to_trust_an_app_with_its_own_certificate_authority() {
        let ca = PrivateCa::new();
        let app = TestServer::start_tls(&ca, |_| Reply::json(200, json!({})));

        let line = deliver(&http::forwarding_agent(), &app.url, &webhook(), None, &NO_WAIT);

        assert!(
            line.starts_with(&format!(
                "12:03:11 UTC  POST {WEBHOOK}  → This computer doesn't trust the certificate {} uses.",
                app.url
            )),
            "{line}"
        );
        assert!(app.requests.lock().unwrap().is_empty());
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
            &http::forwarding_agent(),
            &format!("http://127.0.0.1:{port}/"),
            &webhook(),
            None,
            &NO_WAIT,
        );
        let request = server.join().unwrap();

        // Only one request was taken, so a retry would have ended in "gave up".
        assert!(line.starts_with(&format!("12:03:11 UTC  POST {WEBHOOK}")), "{line}");
        assert!(line.contains("→ 500"), "{line}");
        assert!(request.contains("x-kept: 1"));
        assert!(!request.contains("x-hop"));
    }
}
