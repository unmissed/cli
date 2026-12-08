//! Calls to an Unmissed server's API, signed in with `unmissed login` or an API token.

use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimeParser;
use serde_json::Value;
use ureq::Agent;
use ureq::Body;
use ureq::http::{Request, Response};

use crate::auth::Store;
use crate::output::clean;
use crate::{http, ids};

/// How the CLI proves who it is.
pub enum Auth {
    /// A token from the CLI page, for scripts and CI.
    Token(String),
    /// A sign-in saved by `unmissed login`, renewed as it expires.
    SignIn(Store),
}

pub struct Api {
    pub server: String,
    pub auth: Auth,
}

/// One request to the API.
pub struct Call {
    method: &'static str,
    path: String,
    query: Vec<(String, String)>,
    body: Option<Value>,
    /// What the path names, like "webhook wh_…", for when it isn't found.
    thing: Option<String>,
    /// Fields given as arguments rather than flags, so a `422` names them as such.
    arguments: &'static [&'static str],
}

impl Call {
    pub fn new(method: &'static str, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            query: Vec::new(),
            body: None,
            thing: None,
            arguments: &[],
        }
    }

    pub fn get(path: impl Into<String>) -> Self {
        Self::new("GET", path)
    }

    pub fn post(path: impl Into<String>) -> Self {
        Self::new("POST", path)
    }

    pub fn patch(path: impl Into<String>) -> Self {
        Self::new("PATCH", path)
    }

    pub fn delete(path: impl Into<String>) -> Self {
        Self::new("DELETE", path)
    }

    pub fn query(mut self, name: &str, value: Option<impl ToString>) -> Self {
        if let Some(value) = value {
            self.query.push((name.to_owned(), value.to_string()));
        }
        self
    }

    pub fn json(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }

    pub fn about(mut self, thing: impl Into<String>) -> Self {
        self.thing = Some(thing.into());
        self
    }

    pub fn arguments(mut self, arguments: &'static [&'static str]) -> Self {
        self.arguments = arguments;
        self
    }

    /// Whether the call names a record by its prefixed ID, in the path or the query.
    fn has_ids(&self) -> bool {
        self.path.split('/').any(ids::is_any) || self.query.iter().any(|(_, value)| ids::is_any(value))
    }
}

pub const OLDER_SERVER: &str =
    "Your Unmissed server is older than this CLI. Update the server: https://unmissed.dev/docs/upgrade";

/// For a change the older server made anyway, so it isn't made twice.
pub const OLDER_SERVER_CHANGED: &str = "Your Unmissed server is older than this CLI. It made the change, so don't run this again. Update the server: https://unmissed.dev/docs/upgrade";

/// Whether the answer has a numbered ID, which only a server from before prefixed IDs sends. Every
/// ID the CLI takes is prefixed, so it couldn't use them.
fn numbered(answer: &Value) -> bool {
    match answer {
        Value::Object(fields) => fields
            .iter()
            .any(|(name, value)| ((name == "id" || name.ends_with("_id")) && value.is_number()) || numbered(value)),
        Value::Array(items) => items.iter().any(numbered),
        _ => false,
    }
}

/// Why a call failed, in words for whoever ran the command.
#[derive(Debug)]
pub struct Failure {
    pub message: String,
    pub status: Option<u16>,
    pub retry_after: Option<u64>,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            status: None,
            retry_after: None,
        }
    }

    /// A sign-in that's gone, which only `unmissed login` brings back.
    pub fn ended(message: impl Into<String>) -> Self {
        Self {
            status: Some(401),
            ..Self::new(message)
        }
    }

    /// Trying again won't help, like with a revoked token or a deleted source.
    pub fn permanent(&self) -> bool {
        matches!(self.status, Some(400..=428 | 430..=499))
    }
}

impl From<Failure> for String {
    fn from(failure: Failure) -> Self {
        failure.message
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl Api {
    /// The call's JSON answer.
    pub fn send(&self, call: &Call) -> Result<Value, Failure> {
        self.send_dated(call).map(|(answer, _)| answer)
    }

    /// Like [`Api::send`], with the time on the server's clock when it answered, from its `Date`
    /// header, when it sent one the CLI can read.
    pub fn send_dated(&self, call: &Call) -> Result<(Value, Option<Timestamp>), Failure> {
        let mut response = self.response(&http::agent(), call)?;
        let date = response
            .headers()
            .get("date")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| DateTimeParser::new().parse_timestamp(value).ok());
        let body = response
            .body_mut()
            .with_config()
            .limit(256 * 1024 * 1024)
            .read_to_string()
            .map_err(|error| Failure::new(format!("Couldn't read the answer from {}: {error}", self.server)))?;
        if body.trim().is_empty() {
            return Ok((Value::Null, date));
        }

        let answer: Value = serde_json::from_str(&body).map_err(|_| {
            Failure::new(format!(
                "{} didn't answer like an Unmissed server. Check the address.",
                self.server
            ))
        })?;
        if numbered(&answer) {
            return Err(Failure::new(if call.method == "GET" {
                OLDER_SERVER
            } else {
                OLDER_SERVER_CHANGED
            }));
        }

        Ok((answer, date))
    }

    /// Sends the call, renewing a sign-in the server turned away once. Anything but a success is
    /// a [`Failure`].
    pub fn response(&self, agent: &Agent, call: &Call) -> Result<Response<Body>, Failure> {
        self.response_until(agent, call).map(|(response, _)| response)
    }

    /// Like [`Api::response`], with when the token it used expires, for a sign-in.
    pub fn response_until(&self, agent: &Agent, call: &Call) -> Result<(Response<Body>, Option<i64>), Failure> {
        let (mut token, mut expires_at) = self.bearer(None)?;
        let mut response = self.send_once(agent, call, &token)?;
        if response.status().as_u16() == 401
            && let Auth::SignIn(_) = self.auth
        {
            (token, expires_at) = self.bearer(Some(&token))?;
            response = self.send_once(agent, call, &token)?;
        }

        if response.status().is_success() {
            Ok((response, expires_at))
        } else {
            Err(self.failure(call, response))
        }
    }

    /// A token for the next request, and when it expires for a sign-in. `rejected` is one the
    /// server just turned away.
    pub fn bearer(&self, rejected: Option<&str>) -> Result<(String, Option<i64>), Failure> {
        match &self.auth {
            Auth::Token(token) => Ok((token.clone(), None)),
            Auth::SignIn(store) => {
                let sign_in = store.access_token(&self.server, rejected)?;
                Ok((sign_in.access_token, Some(sign_in.expires_at)))
            }
        }
    }

    fn send_once(&self, agent: &Agent, call: &Call, token: &str) -> Result<Response<Body>, Failure> {
        let mut url = url::Url::parse(&format!("{}{}", self.server, call.path))
            .map_err(|error| Failure::new(format!("{} isn't a URL the CLI can use: {error}", self.server)))?;
        if !call.query.is_empty() {
            url.query_pairs_mut().extend_pairs(&call.query);
        }

        let mut request = Request::builder()
            .method(call.method)
            .uri(url.as_str())
            .header("authorization", format!("Bearer {token}"))
            .header("accept", "application/json")
            .header("user-agent", concat!("unmissed-cli/", env!("CARGO_PKG_VERSION")))
            // Servers turn away a CLI without it, since one from before prefixed IDs would fail
            // on every answer.
            .header("unmissed-ids", "prefixed");
        let body = match &call.body {
            Some(body) => {
                request = request.header("content-type", "application/json");
                body.to_string().into_bytes()
            }
            None => Vec::new(),
        };
        let request = request.body(body).map_err(|error| Failure::new(error.to_string()))?;

        agent.run(request).map_err(|error| {
            Failure::new(http::certificate_problem(&self.server, &error).unwrap_or_else(|| {
                format!(
                    "Couldn't reach {}: {error}. Check the address and your connection.",
                    self.server
                )
            }))
        })
    }

    /// Whether the server is from before prefixed IDs. Since those, a server turns away a CLI that
    /// doesn't say it reads them, before asking who it is, so only an older one wants a sign-in.
    /// Sent without the token, which this doesn't need, to the sources list, which every server
    /// with this API has.
    fn predates_prefixed_ids(&self) -> bool {
        let Ok(request) = Request::get(format!("{}/api/v1/sources", self.server))
            .header("accept", "application/json")
            .header("user-agent", concat!("unmissed-cli/", env!("CARGO_PKG_VERSION")))
            .body(())
        else {
            return false;
        };

        http::token_agent()
            .run(request)
            .is_ok_and(|response| response.status().as_u16() == 401)
    }

    fn failure(&self, call: &Call, mut response: Response<Body>) -> Failure {
        let server = &self.server;
        let status = response.status().as_u16();
        let retry_after = http::retry_after(&response);
        let challenge = response
            .headers()
            .get("www-authenticate")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let too_many = http::too_many(&response);
        let body: Value = response
            .body_mut()
            .read_to_string()
            .ok()
            .and_then(|body| serde_json::from_str(&body).ok())
            .unwrap_or(Value::Null);
        let message = body["message"].as_str().map(clean);

        let message = match status {
            // A server from before prefixed IDs can't find a record by one, or reads it as a
            // name that doesn't match anything.
            400 | 404 | 422 if call.has_ids() && self.predates_prefixed_ids() => OLDER_SERVER.to_owned(),
            401 => match self.auth {
                Auth::Token(_) => format!(
                    "That token doesn't work. Create a new one on the CLI page of {server}, or run `unmissed login {server}`."
                ),
                Auth::SignIn(_) => format!(
                    "Your sign-in to {server} doesn't work anymore. Run `unmissed login {server}` to sign in again."
                ),
            },
            403 if challenge.contains("insufficient_scope") => format!(
                "You signed in with read-only access. Run `unmissed login {server}` and choose full access to do this."
            ),
            403 => message.unwrap_or_else(|| format!("{server} turned this away. Ask an admin to check your role.")),
            404 => match &call.thing {
                Some(thing) => format!("There's no {thing}. It may have been deleted."),
                None => format!("{server} doesn't have this yet. Update Unmissed on your server."),
            },
            422 => invalid(&body, call.arguments)
                .or(message)
                .unwrap_or_else(|| "That didn't work. Check what you sent.".to_owned()),
            429 => too_many,
            500.. => format!("{server} had a problem ({status}). Try again in a moment."),
            _ => message.unwrap_or_else(|| format!("{server} answered {status}.")),
        };

        Failure {
            message,
            status: Some(status),
            retry_after,
        }
    }
}

/// A `422`'s field messages, each under the flag or argument it came from.
fn invalid(body: &Value, arguments: &[&str]) -> Option<String> {
    let errors = body["errors"].as_object().filter(|errors| !errors.is_empty())?;

    let lines: Vec<String> = errors
        .iter()
        .flat_map(|(field, messages)| {
            let name = match field.as_str() {
                "q" => "--search".to_owned(),
                field if arguments.contains(&field) => clean(&field.replace('_', " ")),
                field => clean(&format!("--{}", field.replace('_', "-"))),
            };
            let messages: Vec<String> = match messages {
                Value::Array(messages) => messages.iter().filter_map(Value::as_str).map(clean).collect(),
                Value::String(message) => vec![clean(message)],
                _ => Vec::new(),
            };
            messages.into_iter().map(move |message| format!("{name}: {message}"))
        })
        .collect();

    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::test_server::{Reply, TestServer};

    fn api(server: &TestServer) -> Api {
        Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        }
    }

    fn failure(reply: impl Fn() -> Reply + Send + Sync + 'static, call: Call) -> String {
        let server = TestServer::start(move |_| reply());
        api(&server).send(&call).unwrap_err().message
    }

    #[test]
    fn errors_say_what_to_do_next() {
        let read_only = failure(
            || {
                Reply::json(403, json!({"message": "This app has read-only access."})).header(
                    "www-authenticate",
                    r#"Bearer error="insufficient_scope", scope="write""#,
                )
            },
            Call::post("/api/v1/webhooks/wh_01m8tg8fsmeegv9dm2v41zzgs0/resends"),
        );
        assert!(
            read_only.starts_with("You signed in with read-only access. Run `unmissed login http://127.0.0.1:"),
            "{read_only}"
        );
        assert!(read_only.ends_with("and choose full access to do this."));

        let escaped = failure(
            || Reply::json(409, json!({"message": "Taken.\u{1b}[2J"})),
            Call::post("/api/v1/sources"),
        );
        assert_eq!(escaped, "Taken.\\u{1b}[2J");
        let escaped = failure(
            || Reply::json(422, json!({"errors": {"na\u{1b}me": ["Ta\u{1b}ken."]}})),
            Call::post("/api/v1/sources"),
        );
        assert_eq!(escaped, "--na\\u{1b}me: Ta\\u{1b}ken.");

        let role = failure(
            || {
                Reply::json(
                    403,
                    json!({"message": "Only admins can do that. Ask an admin on your team."}),
                )
            },
            Call::post("/api/v1/sources"),
        );
        assert_eq!(role, "Only admins can do that. Ask an admin on your team.");

        let missing = failure(
            || Reply::json(404, json!({"message": "Not Found"})),
            Call::get("/api/v1/webhooks/wh_01m8tg8fsmeegv9dm2v41zzgs0").about("webhook wh_01m8tg8fsmeegv9dm2v41zzgs0"),
        );
        assert_eq!(
            missing,
            "There's no webhook wh_01m8tg8fsmeegv9dm2v41zzgs0. It may have been deleted."
        );

        let conflict = failure(
            || {
                Reply::json(
                    409,
                    json!({"message": "A source still sends here. Disconnect every source first, then delete it."}),
                )
            },
            Call::delete("/api/v1/destinations/dst_01m8qtdxn8fej9xaw69mkc37sz"),
        );
        assert_eq!(
            conflict,
            "A source still sends here. Disconnect every source first, then delete it."
        );

        let invalid = failure(
            || {
                Reply::json(
                    422,
                    json!({"message": "You already have a source with that name.", "errors": {"name": ["You already have a source with that name."], "retention_days": ["Keep webhooks at least 7 days."], "q": ["Too long."]}}),
                )
            },
            Call::post("/api/v1/sources").arguments(&["name"]),
        );
        assert_eq!(
            invalid,
            "name: You already have a source with that name.\n--search: Too long.\n--retention-days: Keep webhooks at least 7 days."
        );

        let busy = failure(
            || Reply::json(429, json!({"message": "Too many requests."})).header("retry-after", "6"),
            Call::get("/api/v1/webhooks"),
        );
        assert_eq!(busy, "Too many requests. Wait 6 seconds and try again.");

        let one = failure(
            || Reply::json(429, json!({})).header("retry-after", "1"),
            Call::get("/api/v1/webhooks"),
        );
        assert_eq!(one, "Too many requests. Wait 1 second and try again.");

        let broken = failure(
            || Reply::json(500, json!({"message": "Server Error"})),
            Call::get("/api/v1/webhooks"),
        );
        assert!(
            broken.ends_with("had a problem (500). Try again in a moment."),
            "{broken}"
        );

        let token = failure(
            || Reply::json(401, json!({"message": "Unauthenticated."})),
            Call::get("/api/v1/webhooks"),
        );
        assert!(
            token.starts_with("That token doesn't work. Create a new one on the CLI page of"),
            "{token}"
        );
    }

    #[test]
    fn every_request_says_it_reads_prefixed_ids() {
        let server = TestServer::start(|_| Reply::json(200, json!({})));

        api(&server).send(&Call::get("/api/v1/me")).unwrap();

        let request = &server.requests_to("/api/v1/me")[0];
        assert_eq!(request.headers["unmissed-ids"], "prefixed");
        assert!(request.headers["user-agent"].starts_with("unmissed-cli/"));
    }

    #[test]
    fn a_server_from_before_prefixed_ids_is_told_to_update() {
        let older = [
            json!([{"id": 1, "name": "Stripe"}]),
            json!({"webhooks": [{"id": 7, "source": {"id": 1, "name": "Stripe"}}], "next_before": null}),
            json!({"id": "src_01m8qtdwp0f6z8p94yf18m8tf0", "destinations": [{"id": 3}]}),
            json!({"failures": [{"destination_id": 3, "sample_webhook_id": 7, "count": 2}]}),
        ];
        for answer in older {
            let message = failure(move || Reply::json(200, answer.clone()), Call::get("/api/v1/sources"));
            assert_eq!(message, OLDER_SERVER);
        }

        let created = failure(
            || Reply::json(201, json!({"id": 4, "url": "https://app.example.com/billing"})),
            Call::post("/api/v1/destinations"),
        );
        assert_eq!(created, OLDER_SERVER_CHANGED);

        let sent = r#"{"id": 7, "user_id": 3}"#;
        let server = TestServer::start(move |_| {
            Reply::json(
                200,
                json!({
                    "id": "wh_01m8tg8fsmeegv9dm2v41zzgs0",
                    "body": {"content": sent, "size": 23},
                    "deliveries": [{"destination_id": "dst_01m8qtdxn8fej9xaw69mkc37sz", "attempts": [{"response_body": sent}]}],
                }),
            )
        });
        let webhook = api(&server)
            .send(&Call::get("/api/v1/webhooks/wh_01m8tg8fsmeegv9dm2v41zzgs0"))
            .unwrap();
        assert_eq!(webhook["body"]["content"], sent);
        assert_eq!(webhook["deliveries"][0]["attempts"][0]["response_body"], sent);
    }

    #[test]
    fn an_old_cli_is_told_to_update() {
        let message = failure(
            || {
                Reply::json(
                    426,
                    json!({"message": "Update the Unmissed CLI to use this server: brew upgrade unmissed, or run the install script again."}),
                )
            },
            Call::get("/api/v1/me"),
        );
        assert_eq!(
            message,
            "Update the Unmissed CLI to use this server: brew upgrade unmissed, or run the install script again."
        );
    }

    #[test]
    fn a_sign_in_the_server_turned_away_is_renewed_and_tried_again() {
        let server = TestServer::start(|request| match request.path.as_str() {
            "/oauth/token" => Reply::json(
                200,
                json!({"access_token": "unm_at_new", "refresh_token": "unm_rt_new", "expires_in": 3600, "scope": "read write"}),
            ),
            _ if request.bearer() == Some("unm_at_new") => Reply::json(200, json!({"ok": true})),
            _ => Reply::json(401, json!({"message": "Unauthenticated."})),
        });
        let (_dir, store) =
            crate::auth::test_store_with(crate::auth::test_sign_in(&server.url, crate::auth::now() + 3600));
        let api = Api {
            server: server.url.clone(),
            auth: Auth::SignIn(store),
        };

        assert_eq!(api.send(&Call::get("/api/v1/me")).unwrap(), json!({"ok": true}));
        assert_eq!(server.requests_to("/oauth/token").len(), 1);
        assert_eq!(server.requests_to("/api/v1/me").len(), 2);
    }
}
