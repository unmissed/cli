//! `unmissed login` and `unmissed logout`: OAuth with PKCE, through the browser and back to a
//! one-time page the CLI serves on this computer (RFC 8252).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::auth::{CLIENT_ID, SignIn, Store, TokenError, Tokens, now};
use crate::http;
use crate::output::clean;

/// How long the CLI waits for the browser.
pub const WAIT: Duration = Duration::from_secs(5 * 60);

#[derive(Deserialize)]
struct ResourceMetadata {
    resource: String,
    #[serde(default)]
    authorization_servers: Vec<String>,
}

#[derive(Deserialize)]
struct ServerMetadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    revocation_endpoint: Option<String>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

/// A server URL as the CLI keeps it: `https://` when left out, without a trailing slash.
pub fn server_url(input: &str) -> Result<String, String> {
    let input = input.trim();
    let with_scheme = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    let url = url::Url::parse(&with_scheme)
        .ok()
        .filter(|url| matches!(url.scheme(), "https" | "http") && url.host().is_some())
        .ok_or_else(|| format!("{input} isn't a server address. Use one like https://hooks.example.com."))?;
    if url.query().is_some() || url.fragment().is_some() || !url.username().is_empty() {
        return Err(format!(
            "{input} isn't a server address. Use one like https://hooks.example.com."
        ));
    }

    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Signs in to `server` through the browser, saves the sign-in and makes it the default.
/// `open` shows the person the sign-in page.
pub fn login(store: &Store, server: &str, open: &mut dyn FnMut(&str)) -> Result<SignIn, String> {
    let agent = http::agent();
    let resource_url = format!("{server}/.well-known/oauth-protected-resource/api/v1");
    let resource: ResourceMetadata = get_json(&agent, server, &resource_url)?.ok_or_else(|| {
        format!(
            "{server} doesn't support signing in from the CLI yet. Update Unmissed on the server, or set UNMISSED_TOKEN to a token from its CLI page."
        )
    })?;
    check_resource(server, &resource.resource)?;
    let issuer = resource
        .authorization_servers
        .first()
        .ok_or_else(|| format!("{server} didn't say where to sign in. Update Unmissed on the server."))?;
    let mismatched = || format!("{server} gave mismatched sign-in details. Check the address, or ask whoever runs it.");
    if !same_origin(issuer, server) {
        return Err(mismatched());
    }
    let metadata: ServerMetadata = get_json(
        &agent,
        server,
        &format!(
            "{}/.well-known/oauth-authorization-server",
            issuer.trim_end_matches('/')
        ),
    )?
    .ok_or_else(|| format!("{server} didn't say where to sign in. Update Unmissed on the server."))?;
    // Every sign-in step stays on the server's own origin, so a token is never sent to another
    // host, or over plain http when the server is on https.
    let on_server = [&metadata.authorization_endpoint, &metadata.token_endpoint]
        .into_iter()
        .chain(&metadata.revocation_endpoint)
        .all(|endpoint| same_origin(endpoint, server));
    if !same_url(&metadata.issuer, issuer) || !on_server {
        return Err(mismatched());
    }
    if !metadata.code_challenge_methods_supported.is_empty()
        && !metadata
            .code_challenge_methods_supported
            .iter()
            .any(|method| method == "S256")
    {
        return Err(format!(
            "{server} doesn't support a safe sign-in. Update Unmissed on the server."
        ));
    }

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| format!("Couldn't start the sign-in on this computer: {error}"))?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let verifier = random()?;
    let state = random()?;

    let mut authorize = url::Url::parse(&metadata.authorization_endpoint)
        .map_err(|error| format!("{server} gave a sign-in page that isn't a URL: {error}"))?;
    authorize
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", CLIENT_ID)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("code_challenge", &challenge(&verifier))
        .append_pair("code_challenge_method", "S256")
        .append_pair("scope", "read write")
        .append_pair("state", &state)
        .append_pair("resource", &resource.resource);
    open(authorize.as_str());

    let expected_issuer = metadata
        .authorization_response_iss_parameter_supported
        .then_some(metadata.issuer.as_str());
    let code = wait_for_code(&listener, &state, expected_issuer, WAIT)?;

    let mut response = http::token_agent()
        .post(&metadata.token_endpoint)
        .header("accept", "application/json")
        .send_form([
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("client_id", CLIENT_ID),
            ("code_verifier", verifier.as_str()),
            ("resource", resource.resource.as_str()),
        ])
        .map_err(|error| {
            http::certificate_problem(server, &error)
                .unwrap_or_else(|| format!("Couldn't reach {server} to finish signing in: {error}"))
        })?;
    let status = response.status();
    let body = response.body_mut().read_to_string().unwrap_or_default();
    if !status.is_success() {
        let reason = serde_json::from_str::<TokenError>(&body)
            .ok()
            .and_then(|error| error.error_description)
            .map_or_else(|| format!("it answered {status}"), |reason| clean(&reason));
        return Err(format!(
            "{server} didn't finish signing you in: {reason} Run `unmissed login {server}` to try again."
        ));
    }
    let tokens: Tokens =
        serde_json::from_str(&body).map_err(|error| format!("Unexpected answer from {server}: {error}"))?;

    let sign_in = SignIn {
        server: server.to_owned(),
        token_endpoint: metadata.token_endpoint,
        revocation_endpoint: metadata.revocation_endpoint,
        resource: resource.resource,
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires_at: now() + tokens.expires_in,
        scope: tokens.scope.unwrap_or_else(|| "read write".to_owned()),
    };

    let replaced = {
        let _lock = store.lock()?;
        let mut credentials = store.load()?;
        let replaced = credentials.sign_ins.insert(server.to_owned(), sign_in.clone());
        credentials.default = Some(server.to_owned());
        store.save(&credentials)?;
        replaced
    };
    // Signing in again leaves the old sign-in unused, so it's disconnected rather than left to linger.
    if let Some(replaced) = replaced {
        let _ = revoke(&replaced);
    }

    Ok(sign_in)
}

/// Forgets the sign-in for `server` and disconnects it on the server. `Ok(false)` when it's
/// forgotten here but the server couldn't be told.
pub fn logout(store: &Store, server: &str) -> Result<Option<bool>, String> {
    let forgotten = {
        let _lock = store.lock()?;
        let mut credentials = store.load()?;
        let forgotten = credentials.forget(server);
        if forgotten.is_some() {
            store.save(&credentials)?;
        }
        forgotten
    };

    Ok(forgotten.map(|sign_in| revoke(&sign_in).is_ok()))
}

/// Disconnects the sign-in on its server (RFC 7009). A server without a revocation endpoint
/// can't be told, which counts as not reached.
fn revoke(sign_in: &SignIn) -> Result<(), ()> {
    let endpoint = sign_in
        .revocation_endpoint
        .as_deref()
        .filter(|endpoint| same_origin(endpoint, &sign_in.server))
        .ok_or(())?;
    let response = http::token_agent()
        .post(endpoint)
        .send_form([
            ("token", sign_in.refresh_token.as_str()),
            ("token_type_hint", "refresh_token"),
            ("client_id", CLIENT_ID),
        ])
        .map_err(|_| ())?;

    response.status().is_success().then_some(()).ok_or(())
}

/// `Ok(None)` when the server doesn't have it.
fn get_json<T: serde::de::DeserializeOwned>(agent: &ureq::Agent, server: &str, url: &str) -> Result<Option<T>, String> {
    let mut response = agent
        .get(url)
        .header("accept", "application/json")
        .call()
        .map_err(|error| {
            http::certificate_problem(server, &error)
                .unwrap_or_else(|| format!("Couldn't reach {server}: {error}. Check the address and your connection."))
        })?;
    if response.status().as_u16() == 404 {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!(
            "{server} answered {} when asked how to sign in. Check the address.",
            response.status()
        ));
    }
    let body = response.body_mut().read_to_string().unwrap_or_default();

    serde_json::from_str(&body)
        .map(Some)
        .map_err(|_| format!("{server} didn't answer like an Unmissed server. Check the address."))
}

/// A server can only send the CLI to sign in for its own API, so tokens never go elsewhere (RFC 9728).
fn check_resource(server: &str, resource: &str) -> Result<(), String> {
    if same_url(resource, &format!("{server}/api/v1")) {
        return Ok(());
    }
    let scheme = |url: &str| {
        url::Url::parse(url)
            .map(|url| url.scheme().to_owned())
            .unwrap_or_default()
    };
    if scheme(server) == "https" && scheme(resource) == "http" {
        return Err(format!(
            "{server} says its API is at {}, which isn't secure. Ask whoever runs it to set the server's address to {server}.",
            clean(resource)
        ));
    }

    Err(format!(
        "{server} says its API is at {}. Sign in there instead: unmissed login {}",
        clean(resource),
        clean(resource.trim_end_matches("/api/v1"))
    ))
}

pub fn same_origin(url: &str, server: &str) -> bool {
    match (url::Url::parse(url), url::Url::parse(server)) {
        (Ok(url), Ok(server)) => url.origin() == server.origin(),
        _ => false,
    }
}

fn same_url(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin() && a.path().trim_end_matches('/') == b.path().trim_end_matches('/'),
        _ => false,
    }
}

/// 32 random bytes, as 43 URL-safe characters: a PKCE verifier or a `state`.
fn random() -> Result<String, String> {
    let mut bytes = [0; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bytes))
        .map_err(|error| format!("Couldn't get random bytes for the sign-in: {error}"))?;

    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Waits for the browser to come back with a code. Anything that isn't this sign-in's answer,
/// like a request with another `state` from some other page, is turned away and the CLI keeps
/// waiting.
fn wait_for_code(listener: &TcpListener, state: &str, issuer: Option<&str>, wait: Duration) -> Result<String, String> {
    let deadline = Instant::now() + wait;
    listener.set_nonblocking(true).map_err(|error| error.to_string())?;

    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err("Signing in took too long. Run `unmissed login` to try again.".to_owned());
                }
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(error) => return Err(format!("The sign-in on this computer stopped: {error}")),
        };

        match callback(stream, state, issuer) {
            Callback::Code(code) => return Ok(code),
            Callback::Refused(message) => return Err(message),
            Callback::Ignored => {}
        }
    }
}

enum Callback {
    Code(String),
    Refused(String),
    Ignored,
}

fn callback(mut stream: TcpStream, state: &str, issuer: Option<&str>) -> Callback {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Some(target) = request_target(&stream) else {
        return Callback::Ignored;
    };
    let url = url::Url::parse(&format!("http://127.0.0.1{target}")).ok();
    let Some(url) = url.filter(|url| url.path() == "/callback") else {
        respond(&mut stream, 404, "Not found", "There's nothing here.");
        return Callback::Ignored;
    };
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };

    if param("state").as_deref() != Some(state) {
        respond(
            &mut stream,
            400,
            "That sign-in isn't this one",
            "This page came from another sign-in. Go back to your terminal and finish the sign-in it started.",
        );
        return Callback::Ignored;
    }
    // RFC 9207: the answer came from the server the CLI asked, not one pretending to be it.
    if let Some(issuer) = issuer
        && param("iss").as_deref() != Some(issuer)
    {
        respond(
            &mut stream,
            400,
            "Sign-in stopped",
            "The answer came from a different server. Go back to your terminal.",
        );
        return Callback::Refused(
            "The sign-in answer came from a different server, so the CLI stopped. Run `unmissed login` to try again."
                .to_owned(),
        );
    }

    if let Some(error) = param("error") {
        respond(
            &mut stream,
            200,
            "Sign-in cancelled",
            "Nothing was connected. You can close this tab.",
        );
        return Callback::Refused(match error.as_str() {
            "access_denied" => "You cancelled the sign-in. Run `unmissed login` to try again.".to_owned(),
            _ => format!(
                "The sign-in didn't work: {}. Run `unmissed login` to try again.",
                clean(&param("error_description").unwrap_or(error))
            ),
        });
    }

    match param("code") {
        Some(code) => {
            respond(
                &mut stream,
                200,
                "Signed in",
                "The Unmissed CLI is signed in. You can close this tab and go back to your terminal.",
            );
            Callback::Code(code)
        }
        None => {
            respond(
                &mut stream,
                400,
                "Sign-in stopped",
                "The answer had no code. Go back to your terminal.",
            );
            Callback::Refused("The sign-in answer had no code. Run `unmissed login` to try again.".to_owned())
        }
    }
}

/// The path and query of a `GET`, or `None` for anything else.
fn request_target(stream: &TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.take(16 * 1024));
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?.to_owned();
    // Reads the headers, so the browser isn't cut off mid-request.
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 || header.trim().is_empty() {
            break;
        }
    }

    target.starts_with('/').then_some(target)
}

fn respond(stream: &mut TcpStream, status: u16, title: &str, message: &str) {
    let page = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>{title}</title>\
         <body style=\"font-family:system-ui,sans-serif;max-width:32rem;margin:4rem auto;padding:0 1rem\">\
         <h1 style=\"font-size:1.25rem\">{title}</h1><p>{message}</p>"
    );
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {title}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\n\
         cache-control: no-store\r\nreferrer-policy: no-referrer\r\nconnection: close\r\n\r\n{page}",
        page.len()
    );
}

/// Opens `url` in the person's browser, if there is one to open.
pub fn open_browser(url: &str) -> bool {
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };

    std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::auth::tempdir;
    use crate::test_server::{Reply, TestServer};

    /// A server that signs the CLI in, checking PKCE as Unmissed does.
    fn oauth_server() -> (TestServer, Arc<Mutex<HashMap<String, String>>>) {
        let challenges = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let seen = challenges.clone();
        let base = Arc::new(Mutex::new(String::new()));
        let url = base.clone();

        let server = TestServer::start(move |request| {
            let base = url.lock().unwrap().clone();
            match request.path.as_str() {
                "/.well-known/oauth-protected-resource/api/v1" => Reply::json(
                    200,
                    json!({"resource": format!("{base}/api/v1"), "authorization_servers": [base]}),
                ),
                "/.well-known/oauth-authorization-server" => Reply::json(
                    200,
                    json!({
                        "issuer": base,
                        "authorization_endpoint": format!("{base}/oauth/authorize"),
                        "token_endpoint": format!("{base}/oauth/token"),
                        "revocation_endpoint": format!("{base}/oauth/revoke"),
                        "code_challenge_methods_supported": ["S256"],
                        "authorization_response_iss_parameter_supported": true,
                    }),
                ),
                "/oauth/token" => {
                    let form = request.form();
                    let expected = seen.lock().unwrap().get(&form["code"]).cloned();
                    if expected.as_deref() != Some(&challenge(&form["code_verifier"])) {
                        return Reply::json(
                            400,
                            json!({"error": "invalid_grant", "error_description": "The code_verifier doesn't match."}),
                        );
                    }
                    Reply::json(
                        200,
                        json!({"access_token": "unm_at_1", "refresh_token": "unm_rt_1", "expires_in": 3600, "scope": "read write"}),
                    )
                }
                "/oauth/revoke" => Reply::json(200, json!({})),
                _ => Reply::json(404, json!({"message": "Not Found"})),
            }
        });
        *base.lock().unwrap() = server.url.clone();

        (server, challenges)
    }

    /// Stands in for the browser: the person says yes, and the server sends them back with
    /// `answer` added to the redirect.
    fn browser(
        challenges: Arc<Mutex<HashMap<String, String>>>,
        answer: impl Fn(&HashMap<String, String>) -> Vec<(String, String)> + 'static,
    ) -> impl FnMut(&str) {
        move |url: &str| {
            let url = url::Url::parse(url).unwrap();
            let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
            challenges
                .lock()
                .unwrap()
                .insert("code-1".into(), params["code_challenge"].clone());
            let mut back = url::Url::parse(&params["redirect_uri"]).unwrap();
            back.query_pairs_mut().extend_pairs(answer(&params));
            thread::spawn(move || {
                let _ = ureq::get(back.as_str()).call();
            });
        }
    }

    fn approved(issuer: String) -> impl Fn(&HashMap<String, String>) -> Vec<(String, String)> {
        move |params| {
            vec![
                ("code".into(), "code-1".into()),
                ("state".into(), params["state"].clone()),
                ("iss".into(), issuer.clone()),
            ]
        }
    }

    #[test]
    fn signs_in_through_the_browser_with_pkce() {
        let (server, challenges) = oauth_server();
        let dir = tempdir::Dir::new();
        let store = Store::at(dir.path().join("config"));
        let opened = Arc::new(Mutex::new(String::new()));
        let mut browse = browser(challenges, approved(server.url.clone()));
        let saw = opened.clone();

        let sign_in = login(&store, &server.url, &mut |url| {
            *saw.lock().unwrap() = url.to_owned();
            browse(url);
        })
        .unwrap();

        let opened = url::Url::parse(&opened.lock().unwrap()).unwrap();
        let params: HashMap<String, String> = opened.query_pairs().into_owned().collect();
        assert_eq!(opened.path(), "/oauth/authorize");
        assert_eq!(params["client_id"], "unmissed-cli");
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(params["resource"], format!("{}/api/v1", server.url));
        assert_eq!(params["scope"], "read write");
        assert_eq!(params["state"].len(), 43);
        let redirect = url::Url::parse(&params["redirect_uri"]).unwrap();
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        assert_eq!(redirect.path(), "/callback");

        let token = &server.requests_to("/oauth/token")[0].form();
        assert_eq!(token["grant_type"], "authorization_code");
        assert_eq!(token["redirect_uri"], params["redirect_uri"]);
        assert_eq!(token["resource"], params["resource"]);

        assert_eq!(sign_in.access_token, "unm_at_1");
        let credentials = store.load().unwrap();
        assert_eq!(credentials.default.as_deref(), Some(server.url.as_str()));
        assert_eq!(credentials.sign_ins[&server.url], sign_in);
    }

    #[test]
    fn an_answer_for_another_sign_in_is_ignored() {
        let (server, challenges) = oauth_server();
        let dir = tempdir::Dir::new();
        let store = Store::at(dir.path().join("config"));
        let issuer = server.url.clone();
        let forged_status = Arc::new(Mutex::new(None));
        let status = forged_status.clone();

        let sign_in = login(&store, &server.url, &mut |url| {
            let params: HashMap<String, String> = url::Url::parse(url).unwrap().query_pairs().into_owned().collect();
            challenges
                .lock()
                .unwrap()
                .insert("code-1".into(), params["code_challenge"].clone());
            let forged = format!("{}?code=stolen&state=nope&iss={issuer}", params["redirect_uri"]);
            let real = format!(
                "{}?code=code-1&state={}&iss={issuer}",
                params["redirect_uri"], params["state"]
            );
            let status = status.clone();
            // Another page sends a code with the wrong state first.
            thread::spawn(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
                *status.lock().unwrap() = Some(agent.get(&forged).call().unwrap().status().as_u16());
                let _ = agent.get(&real).call();
            });
        })
        .unwrap();

        assert_eq!(*forged_status.lock().unwrap(), Some(400));
        assert_eq!(sign_in.access_token, "unm_at_1");
        let token = server.requests_to("/oauth/token");
        assert_eq!(token.len(), 1);
        assert_eq!(token[0].form()["code"], "code-1");
    }

    #[test]
    fn saying_no_in_the_browser_stops_the_sign_in() {
        let (server, challenges) = oauth_server();
        let dir = tempdir::Dir::new();
        let store = Store::at(dir.path().join("config"));
        let issuer = server.url.clone();
        let mut browse = browser(challenges, move |params| {
            vec![
                ("error".into(), "access_denied".into()),
                ("state".into(), params["state"].clone()),
                ("iss".into(), issuer.clone()),
            ]
        });

        let error = login(&store, &server.url, &mut browse).unwrap_err();

        assert_eq!(error, "You cancelled the sign-in. Run `unmissed login` to try again.");
        assert!(store.load().unwrap().sign_ins.is_empty());
    }

    #[test]
    fn an_answer_from_another_server_stops_the_sign_in() {
        let (server, challenges) = oauth_server();
        let dir = tempdir::Dir::new();
        let store = Store::at(dir.path().join("config"));
        let mut browse = browser(challenges, approved("https://evil.example.com".into()));

        let error = login(&store, &server.url, &mut browse).unwrap_err();

        assert!(
            error.starts_with("The sign-in answer came from a different server"),
            "{error}"
        );
        assert!(server.requests_to("/oauth/token").is_empty());
    }

    #[test]
    fn a_server_cant_send_the_sign_in_elsewhere() {
        let server = TestServer::start(|_| {
            Reply::json(
                200,
                json!({"resource": "https://other.example.com/api/v1", "authorization_servers": ["https://other.example.com"]}),
            )
        });
        let dir = tempdir::Dir::new();
        let store = Store::at(dir.path().join("config"));

        let error = login(&store, &server.url, &mut |_| panic!("opened the browser")).unwrap_err();

        assert!(
            error.contains("says its API is at https://other.example.com/api/v1"),
            "{error}"
        );
        assert!(error.ends_with("unmissed login https://other.example.com"), "{error}");
    }

    #[test]
    fn a_server_cant_send_tokens_to_another_host() {
        let server = TestServer::start(|request| {
            let base = format!("http://{}", request.headers["host"]);
            match request.path.as_str() {
                "/.well-known/oauth-protected-resource/api/v1" => Reply::json(
                    200,
                    json!({"resource": format!("{base}/api/v1"), "authorization_servers": [base]}),
                ),
                _ => Reply::json(
                    200,
                    json!({
                        "issuer": base,
                        "authorization_endpoint": format!("{base}/oauth/authorize"),
                        "token_endpoint": "https://tokens.example.com/oauth/token",
                    }),
                ),
            }
        });
        let dir = tempdir::Dir::new();
        let store = Store::at(dir.path().join("config"));

        let error = login(&store, &server.url, &mut |_| panic!("opened the browser")).unwrap_err();

        assert_eq!(
            error,
            format!(
                "{} gave mismatched sign-in details. Check the address, or ask whoever runs it.",
                server.url
            )
        );
    }

    #[test]
    fn a_server_on_https_cant_send_the_sign_in_over_http() {
        assert_eq!(
            check_resource("https://hooks.example.com", "http://hooks.example.com/api/v1").unwrap_err(),
            "https://hooks.example.com says its API is at http://hooks.example.com/api/v1, which isn't secure. \
             Ask whoever runs it to set the server's address to https://hooks.example.com."
        );
        assert!(
            check_resource("https://hooks.example.com", "HTTP://hooks.example.com/api/v1")
                .unwrap_err()
                .contains("which isn't secure")
        );
        assert!(check_resource("https://hooks.example.com", "https://hooks.example.com/api/v1/").is_ok());
    }

    #[test]
    fn an_older_server_says_to_use_a_token() {
        let server = TestServer::start(|_| Reply::json(404, json!({"message": "Not Found"})));
        let dir = tempdir::Dir::new();
        let store = Store::at(dir.path().join("config"));

        let error = login(&store, &server.url, &mut |_| panic!("opened the browser")).unwrap_err();

        assert!(error.contains("doesn't support signing in from the CLI yet"), "{error}");
        assert!(error.contains("UNMISSED_TOKEN"), "{error}");
    }

    #[test]
    fn logging_out_disconnects_and_forgets() {
        let (server, _) = oauth_server();
        let (_dir, store) = crate::auth::test_store_with(crate::auth::test_sign_in(&server.url, now() + 3600));

        assert_eq!(logout(&store, &server.url).unwrap(), Some(true));

        let revoked = server.requests_to("/oauth/revoke")[0].form();
        assert_eq!(revoked["token"], "unm_rt_0");
        assert_eq!(revoked["client_id"], "unmissed-cli");
        let credentials = store.load().unwrap();
        assert!(credentials.sign_ins.is_empty());
        assert_eq!(credentials.default, None);
        assert_eq!(logout(&store, &server.url).unwrap(), None);
    }

    #[test]
    fn a_saved_sign_in_never_sends_its_token_to_another_host() {
        let (server, _) = oauth_server();
        let mut saved = crate::auth::test_sign_in(&server.url, now() - 10);
        saved.token_endpoint = "http://127.0.0.1:9/oauth/token".into();
        saved.revocation_endpoint = Some("http://127.0.0.1:9/oauth/revoke".into());
        let (_dir, store) = crate::auth::test_store_with(saved);

        let error = store.access_token(&server.url, None).unwrap_err().message;
        assert!(error.starts_with("Your sign-in to"), "{error}");

        let (_dir, store) = crate::auth::test_store_with(crate::auth::SignIn {
            revocation_endpoint: Some("http://127.0.0.1:9/oauth/revoke".into()),
            ..crate::auth::test_sign_in(&server.url, now() + 3600)
        });
        assert_eq!(logout(&store, &server.url).unwrap(), Some(false));
        assert!(store.load().unwrap().sign_ins.is_empty());
    }

    #[test]
    fn a_redirected_revoke_doesnt_count_as_disconnected() {
        let server = TestServer::start(|request| match request.path.as_str() {
            "/oauth/revoke" => Reply::json(302, json!({})).header("location", "/login"),
            _ => Reply::json(200, json!({})),
        });
        let (_dir, store) = crate::auth::test_store_with(crate::auth::test_sign_in(&server.url, now() + 3600));

        assert_eq!(logout(&store, &server.url).unwrap(), Some(false));
        assert!(server.requests_to("/login").is_empty());
    }

    #[test]
    fn server_addresses_are_kept_one_way() {
        assert_eq!(server_url("hooks.example.com/").unwrap(), "https://hooks.example.com");
        assert_eq!(server_url("http://localhost:8080").unwrap(), "http://localhost:8080");
        assert_eq!(
            server_url("HTTPS://Hooks.Example.com/unmissed/").unwrap(),
            "https://hooks.example.com/unmissed"
        );
        assert!(server_url("ftp://hooks.example.com").is_err());
        assert!(server_url("https://hooks.example.com/?x=1").is_err());
    }
}
