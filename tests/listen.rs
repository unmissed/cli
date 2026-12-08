//! `unmissed listen` against a server that streams a few webhooks and drops, then finds the source
//! gone when the command reconnects, so it stops.

use std::process::{Command, Output};

use serde_json::{Value, json};

#[allow(dead_code)]
#[path = "../src/test_server.rs"]
mod test_server;

use test_server::{Reply, Request, TestServer};

const SUPABASE: &str = "src_01m8qtdwp0f6z8p94yf18m8tf0";
const STRIPE: &str = "src_01m8qtdwp0f6z8p94yf18m8tf1";
const UNCHECKED: &str = "src_01m8qtdwp0f6z8p94yf18m8tf2";
const READY: &str = "wh_01m8tg8fsmeegv9dm2v41zzgs0";
const WEBHOOKS: [&str; 2] = ["wh_01m8tg8fsmeegv9dm2v41zzgs1", "wh_01m8tg8fsmeegv9dm2v41zzgs2"];

const HINT: &str =
    "Supabase webhooks need your secret to reach your app. Run it again with --secret <your Supabase webhook secret>.";

/// A server with a Supabase source, one with no secret saved, and a Stripe source, each streaming
/// two webhooks whose `x-webhook-secret` header the server hid.
fn server() -> TestServer {
    TestServer::start(|request| match request.path.as_str() {
        "/api/v1/sources" => Reply::json(
            200,
            json!([
                {"id": SUPABASE, "name": "Orders", "signature_scheme": "supabase", "signature_header": "x-webhook-secret", "signatures_unchecked": false},
                {"id": UNCHECKED, "name": "Imported", "signature_scheme": "supabase", "signature_header": "x-webhook-secret", "signatures_unchecked": true},
                {"id": STRIPE, "name": "Stripe", "signature_scheme": "stripe", "signature_header": null},
            ]),
        ),
        _ if request.query.contains_key("after") => Reply::json(404, json!({"message": "Not Found"})),
        _ => stream(WEBHOOKS.iter().map(|id| webhook(id)).collect()),
    })
}

/// A webhook as an older server streams it, with no `cursor`.
fn webhook(id: &str) -> Value {
    json!({
        "id": id,
        "method": "POST",
        "headers": [["content-type", "application/json"], ["X-Webhook-Secret", "hidden"]],
        "body": "e30=",
        "rejection": null,
        "duplicate_of": null,
        "created_at": "2026-12-04T12:03:11Z",
    })
}

fn with_cursor(mut webhook: Value, cursor: Value) -> Value {
    webhook["cursor"] = cursor;
    webhook
}

/// A stream that starts at `READY`, sends `webhooks`, then drops.
fn stream(webhooks: Vec<Value>) -> Reply {
    let webhooks: String = webhooks
        .iter()
        .map(|webhook| {
            format!(
                "id: {}\nevent: webhook\ndata: {webhook}\n\n",
                webhook["id"].as_str().unwrap()
            )
        })
        .collect();
    Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: format!("event: ready\ndata: {READY}\n\n{webhooks}"),
    }
}

/// A Stripe source whose first stream sends `webhooks` and drops, and whose later streams
/// `reconnect` answers.
fn dropping_server(webhooks: Vec<Value>, reconnect: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> TestServer {
    TestServer::start(move |request| match request.path.as_str() {
        "/api/v1/sources" => Reply::json(
            200,
            json!([{"id": STRIPE, "name": "Stripe", "signature_scheme": "stripe", "signature_header": null}]),
        ),
        _ if request.query.is_empty() => stream(webhooks.clone()),
        _ => reconnect(request),
    })
}

fn source_gone() -> Reply {
    Reply::json(404, json!({"message": "Not Found"}))
}

const GONE: &str = "There's no source Stripe. It may have been deleted.\n";

fn streams(server: &TestServer) -> Vec<Request> {
    server.requests_to(&format!("/api/v1/sources/{STRIPE}/stream"))
}

fn listen(server: &TestServer, app: &TestServer, args: &[&str], secret: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_unmissed"));
    command
        .arg("listen")
        .args(args)
        .args(["--forward", &app.url])
        .env("UNMISSED_URL", &server.url)
        .env("UNMISSED_TOKEN", "unm_test")
        .env_remove("UNMISSED_SECRET");
    if let Some(secret) = secret {
        command.env("UNMISSED_SECRET", secret);
    }
    command.output().unwrap()
}

fn app() -> TestServer {
    TestServer::start(|_| Reply::json(200, json!({})))
}

/// The `x-webhook-secret` header of every webhook the app took, when they all had the same one.
fn forwarded_secret(app: &TestServer) -> String {
    let requests = app.requests.lock().unwrap();
    assert_eq!(requests.len(), WEBHOOKS.len());
    let secret = requests[0].headers["x-webhook-secret"].clone();
    assert!(
        requests
            .iter()
            .all(|request| request.headers["x-webhook-secret"] == secret)
    );
    secret
}

#[test]
fn puts_a_supabase_secret_back_before_forwarding() {
    let (server, app) = (server(), app());

    let output = listen(&server, &app, &["Orders", "--secret", "s3cret"], None);

    assert_eq!(forwarded_secret(&app), "s3cret");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains(HINT), "{stderr}");
}

#[test]
fn takes_the_secret_from_the_environment() {
    let (server, app) = (server(), app());

    listen(&server, &app, &["Orders"], Some("s3cret"));

    assert_eq!(forwarded_secret(&app), "s3cret");
}

#[test]
fn says_how_to_give_a_supabase_secret_once() {
    let (server, app) = (server(), app());

    let output = listen(&server, &app, &["Orders"], None);

    assert_eq!(forwarded_secret(&app), "hidden");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for id in WEBHOOKS {
        assert!(stdout.contains(&format!("POST {id}  → 200")), "{stdout}");
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.matches(HINT).count(), 1, "{stderr}");
}

#[test]
fn leaves_other_sources_headers_alone() {
    let (server, app) = (server(), app());

    let output = listen(&server, &app, &["Stripe", "--secret", "s3cret"], None);

    assert_eq!(forwarded_secret(&app), "hidden");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains(HINT), "{stderr}");
}

#[test]
fn takes_a_secret_that_starts_with_a_dash() {
    let (server, app) = (server(), app());

    let output = listen(&server, &app, &["Orders", "--secret", "-s3cret"], None);

    assert_eq!(forwarded_secret(&app), "-s3cret");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("s3cret"), "{stderr}");
}

#[test]
fn wont_add_the_secret_to_webhooks_nothing_checked() {
    let (server, app) = (server(), app());

    let output = listen(&server, &app, &["Imported", "--secret", "s3cret"], None);

    assert_eq!(forwarded_secret(&app), "hidden");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let unchecked = format!(
        "This source has no secret saved, so Unmissed can't check its webhooks and the CLI won't add your secret. Save it with `unmissed sources update {UNCHECKED} --signing-secret -`, then run this again."
    );
    assert_eq!(stderr.matches(&unchecked).count(), 1, "{stderr}");
    assert!(!stderr.contains(HINT), "{stderr}");
}

#[test]
fn stops_adding_the_secret_once_it_is_removed_from_the_source() {
    // The secret is removed while the first stream runs, so the source reads as unchecked from
    // then on. The second stream sends one more webhook, and the third finds the source gone.
    let server = TestServer::start(|request| match request.path.as_str() {
        "/api/v1/sources" => Reply::json(
            200,
            json!([{"id": SUPABASE, "name": "Orders", "signature_scheme": "supabase", "signature_header": "x-webhook-secret", "signatures_unchecked": false}]),
        ),
        path if path == format!("/api/v1/sources/{SUPABASE}") => Reply::json(
            200,
            json!({"id": SUPABASE, "name": "Orders", "signature_scheme": "supabase", "signature_header": "x-webhook-secret", "signatures_unchecked": true}),
        ),
        _ => match request.query.get("after").map(String::as_str) {
            None => stream(vec![webhook(WEBHOOKS[0])]),
            Some(after) if after == WEBHOOKS[0] => stream(vec![webhook(WEBHOOKS[1])]),
            Some(_) => Reply::json(404, json!({"message": "Not Found"})),
        },
    });
    let app = app();

    let output = listen(&server, &app, &["Orders", "--secret", "s3cret"], None);

    let secrets: Vec<String> = app
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| request.headers["x-webhook-secret"].clone())
        .collect();
    assert_eq!(secrets, ["s3cret", "hidden"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr
            .matches("This source has no secret saved, so Unmissed can't check its webhooks and the CLI won't add your secret.")
            .count(),
        1,
        "{stderr}"
    );
}

#[test]
fn picks_up_from_the_last_cursor_after_a_drop() {
    // The second webhook committed late, so its ID is lower but its cursor comes later. The third
    // arrives while the server catches up, with no cursor.
    let server = dropping_server(
        vec![
            with_cursor(webhook(WEBHOOKS[1]), json!("Y3Vyc29yLTE")),
            with_cursor(webhook(WEBHOOKS[0]), json!("Y3Vyc29yLTI")),
            with_cursor(webhook("wh_01m8tg8fsmeegv9dm2v41zzgs3"), Value::Null),
        ],
        |_| source_gone(),
    );
    let app = app();

    let output = listen(&server, &app, &["Stripe"], None);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.ends_with(GONE), "{stderr}");
    assert_eq!(app.requests.lock().unwrap().len(), 3);
    let streams = streams(&server);
    assert_eq!(streams.len(), 2);
    assert!(streams[0].query.is_empty(), "{:?}", streams[0].query);
    assert_eq!(streams[1].query["cursor"], "Y3Vyc29yLTI");
    assert_eq!(streams[1].query["after"], "wh_01m8tg8fsmeegv9dm2v41zzgs3");
}

#[test]
fn picks_up_after_the_highest_webhook_on_a_server_without_cursors() {
    let server = dropping_server(vec![webhook(WEBHOOKS[1]), webhook(WEBHOOKS[0])], |_| source_gone());
    let app = app();

    let output = listen(&server, &app, &["Stripe"], None);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(app.requests.lock().unwrap().len(), 2);
    let streams = streams(&server);
    assert_eq!(streams.len(), 2);
    assert!(!streams[1].query.contains_key("cursor"), "{:?}", streams[1].query);
    assert_eq!(streams[1].query["after"], WEBHOOKS[1]);
}

#[test]
fn picks_up_where_the_stream_started_before_any_webhook() {
    let server = dropping_server(Vec::new(), |_| source_gone());

    let output = listen(&server, &app(), &["Stripe"], None);

    assert_eq!(output.status.code(), Some(1));
    let streams = streams(&server);
    assert_eq!(streams.len(), 2);
    assert!(!streams[1].query.contains_key("cursor"), "{:?}", streams[1].query);
    assert_eq!(streams[1].query["after"], READY);
}

#[test]
fn keeps_going_without_a_replay_when_the_server_turns_down_the_cursor() {
    const NEW: &str = "wh_01m8tg8fsmeegv9dm2v41zzgs3";
    let server = dropping_server(
        vec![
            with_cursor(webhook(WEBHOOKS[0]), json!("Y3Vyc29yLTE")),
            with_cursor(webhook(WEBHOOKS[1]), json!("Y3Vyc29yLTI")),
        ],
        |request| match request.query.get("cursor").map(String::as_str) {
            Some("Y3Vyc29yLTI") => Reply::json(
                422,
                json!({"message": "That isn't a cursor this server gave out.", "errors": {"cursor": ["That isn't a cursor this server gave out. Leave it out to listen from now on."]}}),
            ),
            // Picking up after `after` sends the last minute again, with no cursor while it does.
            None => stream(vec![
                with_cursor(webhook(WEBHOOKS[1]), Value::Null),
                with_cursor(webhook(NEW), json!("Y3Vyc29yLTM")),
            ]),
            Some(_) => source_gone(),
        },
    );
    let app = app();

    let output = listen(&server, &app, &["Stripe"], None);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr.ends_with(GONE), "{stderr}");
    assert!(!stderr.contains("cursor"), "{stderr}");
    assert_eq!(app.requests.lock().unwrap().len(), 3);
    let stdout = String::from_utf8_lossy(&output.stdout);
    for id in [WEBHOOKS[0], WEBHOOKS[1], NEW] {
        assert_eq!(stdout.matches(&format!("POST {id}  → 200")).count(), 1, "{stdout}");
    }
    let streams = streams(&server);
    assert_eq!(streams.len(), 4);
    assert_eq!(streams[1].query["cursor"], "Y3Vyc29yLTI");
    assert!(!streams[2].query.contains_key("cursor"), "{:?}", streams[2].query);
    assert_eq!(streams[2].query["after"], WEBHOOKS[1]);
    assert_eq!(streams[3].query["cursor"], "Y3Vyc29yLTM");
    assert_eq!(streams[3].query["after"], NEW);
}

#[test]
fn leaves_out_a_cursor_too_long_to_send_back() {
    let server = dropping_server(
        vec![
            with_cursor(webhook(WEBHOOKS[0]), json!("Y3Vyc29yLTE")),
            with_cursor(webhook(WEBHOOKS[1]), json!("A".repeat(5000))),
        ],
        |_| source_gone(),
    );

    let output = listen(&server, &app(), &["Stripe"], None);

    assert_eq!(output.status.code(), Some(1));
    let streams = streams(&server);
    assert_eq!(streams.len(), 2);
    assert!(!streams[1].query.contains_key("cursor"), "{:?}", streams[1].query);
    assert_eq!(streams[1].query["after"], WEBHOOKS[1]);
}
