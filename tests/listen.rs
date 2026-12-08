//! `unmissed listen` against a server that streams one webhook, then finds the source gone so the
//! command stops.

use std::process::{Command, Output};

use serde_json::json;

#[allow(dead_code)]
#[path = "../src/test_server.rs"]
mod test_server;

use test_server::{Reply, TestServer};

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
        _ => {
            let webhooks: String = WEBHOOKS
                .iter()
                .map(|id| {
                    let webhook = json!({
                        "id": id,
                        "method": "POST",
                        "headers": [["content-type", "application/json"], ["X-Webhook-Secret", "hidden"]],
                        "body": "e30=",
                        "rejection": null,
                        "duplicate_of": null,
                        "created_at": "2026-12-04T12:03:11Z",
                    });
                    format!("event: webhook\ndata: {webhook}\n\n")
                })
                .collect();
            Reply {
                status: 200,
                headers: vec![("content-type".into(), "text/event-stream".into())],
                body: format!("event: ready\ndata: {READY}\n\n{webhooks}"),
            }
        }
    })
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
