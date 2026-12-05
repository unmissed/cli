//! `unmissed webhooks`: find webhooks, see how they went, and resend them.

use std::thread;
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::api::{Api, Call};
use crate::output::{Output, clean, count, or_dash, size, table, thousands};

#[derive(Subcommand)]
pub enum Command {
    /// List and search webhooks, newest first.
    List(ListArgs),
    /// Show one webhook: its headers, body and every delivery.
    Show {
        /// The webhook's id, like 42.
        id: i64,
        /// The whole body. Without it, the first 4 KB.
        #[arg(long)]
        full: bool,
    },
    /// What's failing, grouped by destination and response.
    Failures {
        #[command(flatten)]
        filters: Filters,
    },
    /// Resend one webhook by id, or many with --status and other filters.
    Resend(ResendArgs),
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Status {
    Failed,
    Retrying,
    Pending,
    Delivered,
    Rejected,
    Duplicate,
    Skipped,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Retrying => "retrying",
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Rejected => "rejected",
            Self::Duplicate => "duplicate",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Args)]
pub struct Filters {
    /// Only this source's webhooks, by name or id.
    #[arg(long)]
    source: Option<String>,
    /// Only webhooks sent to this destination, by id.
    #[arg(long)]
    destination: Option<i64>,
    /// Only webhooks received since then: a time like 2026-12-05T09:00:00Z, or a span like 30m, 1h or 7d.
    #[arg(long)]
    since: Option<String>,
    /// Only webhooks received before then, written like --since.
    #[arg(long)]
    until: Option<String>,
}

#[derive(Args)]
pub struct ListArgs {
    #[command(flatten)]
    filters: Filters,
    /// Only webhooks with this outcome.
    #[arg(long, value_enum)]
    status: Option<Status>,
    /// Text in the body or headers, or an id like #42.
    #[arg(long, short = 'q')]
    search: Option<String>,
    /// Only webhooks older than this id, for the next page.
    #[arg(long)]
    before: Option<i64>,
    /// How many to list, up to 100.
    #[arg(long, default_value_t = 50)]
    limit: u32,
}

#[derive(Args)]
pub struct ResendArgs {
    /// The webhook to resend. Leave it out to resend every webhook matching --status and the filters.
    id: Option<i64>,
    #[command(flatten)]
    filters: Filters,
    /// Which webhooks to resend, like failed.
    #[arg(long, value_enum)]
    status: Option<Status>,
    /// Text in the body or headers.
    #[arg(long, short = 'q')]
    search: Option<String>,
    /// Only webhooks older than this id.
    #[arg(long)]
    before: Option<i64>,
    /// Count what would be resent, and stop.
    #[arg(long)]
    dry_run: bool,
    /// Resend without asking first.
    #[arg(long, short)]
    yes: bool,
}

pub fn run(api: &Api, command: Command, out: &mut Output) -> Result<(), String> {
    match command {
        Command::List(args) => list(api, args, out),
        Command::Show { id, full } => show(api, id, full, out),
        Command::Failures { filters } => failures(api, filters, out),
        Command::Resend(args) => match args.id {
            Some(id) => resend_one(api, id, args, out),
            None => resend_many(api, args, out),
        },
    }
}

impl Filters {
    fn apply(&self, call: Call) -> Call {
        call.query("source", self.source.as_deref())
            .query("destination", self.destination)
            .query("since", self.since.as_deref())
            .query("until", self.until.as_deref())
    }
}

fn list(api: &Api, args: ListArgs, out: &mut Output) -> Result<(), String> {
    let call = args
        .filters
        .apply(Call::get("/api/v1/webhooks"))
        .query("status", args.status.map(Status::name))
        .query("q", args.search.as_deref())
        .query("before", args.before)
        .query("limit", Some(args.limit));
    let page = api.send(&call)?;
    if out.json {
        out.print_json(&page);
        return Ok(());
    }

    let webhooks = page["webhooks"].as_array().cloned().unwrap_or_default();
    if webhooks.is_empty() {
        out.line(if args.before.is_some() {
            "No older webhooks match."
        } else {
            "No webhooks match."
        });
        return Ok(());
    }

    let rows: Vec<Vec<String>> = webhooks
        .iter()
        .map(|webhook| {
            let status = match webhook["last_status_code"].as_u64() {
                Some(code) if matches!(webhook["status"].as_str(), Some("failed" | "retrying")) => {
                    format!("{} ({code})", or_dash(&webhook["status"]))
                }
                _ => or_dash(&webhook["status"]),
            };
            vec![
                format!("#{}", webhook["id"]),
                out.time(webhook["created_at"].as_str().unwrap_or_default()),
                or_dash(&webhook["source"]["name"]),
                or_dash(&webhook["event_type"]),
                status,
                format!(
                    "{}/{}",
                    webhook["delivered_count"].as_u64().unwrap_or(0),
                    webhook["destinations_count"].as_u64().unwrap_or(0)
                ),
            ]
        })
        .collect();
    out.line(table(
        &["ID", "RECEIVED", "SOURCE", "EVENT", "STATUS", "DELIVERED"],
        &rows,
    ));

    if let Some(next) = page["next_before"].as_i64() {
        out.line(format!("\nThere are older ones. Add --before {next} to see them."));
    }

    Ok(())
}

fn show(api: &Api, id: i64, full: bool, out: &mut Output) -> Result<(), String> {
    let call = Call::get(format!("/api/v1/webhooks/{id}"))
        .query("body", full.then_some("full"))
        .about(format!("webhook #{id}"));
    let webhook = api.send(&call)?;
    if out.json {
        out.print_json(&webhook);
        return Ok(());
    }

    out.line(format!("Webhook #{id} from {}", or_dash(&webhook["source"]["name"])));
    out.line(format!(
        "Received  {}",
        out.time(webhook["created_at"].as_str().unwrap_or_default())
    ));
    out.line(format!("Method    {}", or_dash(&webhook["method"])));
    out.line(format!("Event     {}", or_dash(&webhook["event_type"])));
    if let Some(rejection) = webhook["rejection"].as_str() {
        out.line(format!("Rejected  {}", clean(rejection)));
    }
    if let Some(original) = webhook["duplicate_of"].as_i64() {
        out.line(format!("Copy of   #{original}"));
    }

    out.line("\nHeaders");
    for header in webhook["headers"].as_array().into_iter().flatten() {
        out.line(format!("  {}: {}", or_dash(&header[0]), or_dash(&header[1])));
    }

    let body = &webhook["body"];
    let total = body["size"].as_u64().unwrap_or(0);
    let heading = match (body["truncated"].as_bool(), body["encoding"].as_str()) {
        (Some(true), _) => format!(
            "\nBody, the first {} of {}. Add --full for all of it.",
            size(body["content"].as_str().map_or(0, |content| content.len() as u64)),
            size(total)
        ),
        (_, Some("base64")) => format!("\nBody, {} of binary data as base64", size(total)),
        _ => format!("\nBody, {}", size(total)),
    };
    out.line(heading);
    // Indented like the headers, so nothing in a body can pass for the CLI's own lines.
    for line in clean(body["content"].as_str().unwrap_or_default()).lines() {
        out.line(format!("  {line}"));
    }

    let destinations = webhook["destinations"].as_array().cloned().unwrap_or_default();
    let deliveries = webhook["deliveries"].as_array().cloned().unwrap_or_default();
    out.line("\nDeliveries");
    if deliveries.is_empty() {
        out.line(match destinations.len() {
            0 => "  None. Its source sends to no destination, so it's held.".to_owned(),
            _ => "  None yet.".to_owned(),
        });
    }
    for delivery in &deliveries {
        let attempts = delivery["attempts_count"].as_u64().unwrap_or(0);
        let mut line = format!(
            "  Destination #{} {}  {}  {}",
            delivery["destination_id"],
            or_dash(&delivery["url"]),
            or_dash(&delivery["status"]),
            count(attempts, "attempt"),
        );
        if let Some(code) = delivery["last_status_code"].as_u64() {
            line.push_str(&format!(", last answered {code}"));
        }
        if let Some(error) = delivery["last_error"].as_str() {
            line.push_str(&format!(", {}", clean(error)));
        }
        if let Some(next) = delivery["next_attempt_at"].as_str() {
            line.push_str(&format!(", next try {}", out.time(next)));
        }
        out.line(line);
        if let Some(response) = delivery["attempts"][0]["response_body"]
            .as_str()
            .filter(|body| !body.is_empty())
        {
            out.line(format!("    Last response: {}", one_line(response)));
        }
    }

    Ok(())
}

fn failures(api: &Api, filters: Filters, out: &mut Output) -> Result<(), String> {
    let summary = api.send(&filters.apply(Call::get("/api/v1/failures")))?;
    if out.json {
        out.print_json(&summary);
        return Ok(());
    }

    let groups = summary["failures"].as_array().cloned().unwrap_or_default();
    if groups.is_empty() {
        out.line(match filters.since {
            Some(_) => "Nothing failed in that time.",
            None => "Nothing failed in the last 24 hours.",
        });
        return Ok(());
    }

    for (index, group) in groups.iter().enumerate() {
        if index > 0 {
            out.line("");
        }
        let how = match (group["status_code"].as_u64(), group["error"].as_str()) {
            (Some(code), _) => format!("answered {code}"),
            (None, Some(error)) => format!("couldn't be reached: {}", clean(error)),
            (None, None) => "failed".to_owned(),
        };
        out.line(format!(
            "{} to destination #{} {} {how}",
            count(group["count"].as_u64().unwrap_or(0), "webhook"),
            group["destination_id"],
            or_dash(&group["url"]),
        ));
        out.line(format!(
            "  {} still being retried, {} given up on. Last failed {}.",
            thousands(group["retrying"].as_u64().unwrap_or(0)),
            thousands(group["gave_up"].as_u64().unwrap_or(0)),
            out.time(group["last_failed_at"].as_str().unwrap_or_default()),
        ));
        out.line(format!(
            "  See one: unmissed webhooks show {}",
            group["sample_webhook_id"]
        ));
        if let Some(response) = group["sample_response"].as_str().filter(|body| !body.is_empty()) {
            out.line(format!("  It answered: {}", one_line(response)));
        }
    }

    Ok(())
}

fn resend_one(api: &Api, id: i64, args: ResendArgs, out: &mut Output) -> Result<(), String> {
    let filters = &args.filters;
    if args.status.is_some()
        || args.search.is_some()
        || args.before.is_some()
        || args.dry_run
        || filters.source.is_some()
        || filters.since.is_some()
        || filters.until.is_some()
    {
        return Err(format!(
            "To resend webhook #{id}, pass only its id and --destination. To resend many, leave out the id."
        ));
    }
    let call = Call::post(format!("/api/v1/webhooks/{id}/resends"))
        .query("destination", args.filters.destination)
        .about(format!("webhook #{id}"));
    let resent = api.send(&call)?;
    if out.json {
        out.print_json(&resent);
        return Ok(());
    }

    let destinations: Vec<String> = resent["destination_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|id| format!("#{id}"))
        .collect();
    out.line(match destinations.as_slice() {
        [one] => format!("Resending webhook #{id} to destination {one}."),
        many => format!(
            "Resending webhook #{id} to {}: {}.",
            count(many.len() as u64, "destination"),
            many.join(", ")
        ),
    });

    Ok(())
}

/// Counts first, asks, then resends 1,000 at a time until every match is sent.
fn resend_many(api: &Api, args: ResendArgs, out: &mut Output) -> Result<(), String> {
    let Some(status) = args.status else {
        return Err(
            "Pass a webhook id to resend one, or --status to resend many, like `unmissed webhooks resend --status failed --since 1h`."
                .to_owned(),
        );
    };
    let call = |before: Option<i64>, dry_run: bool| {
        args.filters
            .apply(Call::post("/api/v1/resends"))
            .query("status", Some(status.name()))
            .query("q", args.search.as_deref())
            .query("before", before)
            .query("dry_run", Some(dry_run))
    };

    // Pinned to the webhooks there are now, so ones arriving while the person decides aren't
    // sent too.
    let pinned = match args.before {
        Some(before) => before,
        // With no webhooks yet, nothing older than the first id can match.
        None => newest(api)?.map_or(1, |id| id + 1),
    };
    let preview = send_waiting(api, &call(Some(pinned), true), out)?;
    let matched = preview["matched"].as_u64().unwrap_or(0);
    if args.dry_run || matched == 0 {
        if out.json {
            out.print_json(&preview);
        } else {
            out.line(match matched {
                0 => "No webhooks match, so there's nothing to resend.".to_owned(),
                _ => format!("{}. Nothing was resent.", matching(matched)),
            });
        }
        return Ok(());
    }

    if !out.json {
        out.line(format!("{}.", matching(matched)));
    }
    if !out.confirm(&format!("Resend {}?", count(matched, "webhook")), args.yes)? {
        out.line("Nothing was resent.");
        return Ok(());
    }

    let mut before = Some(pinned);
    let mut resent = 0;
    let mut batches = Vec::new();
    loop {
        let batch = send_waiting(api, &call(before, false), out)?;
        resent += batch["resent"].as_u64().unwrap_or(0);
        let next = batch["next_before"].as_i64().filter(|_| batch["capped"] == true);
        batches.push(batch);

        match next {
            Some(next) => {
                if !out.json {
                    out.line(format!("Resent {} so far...", count(resent, "webhook")));
                }
                before = Some(next);
            }
            None => break,
        }
    }

    if out.json {
        out.print_json(&json!({ "matched": matched, "resent": resent, "batches": batches }));
    } else {
        out.line(format!("Resent {}.", count(resent, "webhook")));
    }

    Ok(())
}

/// The id of the newest webhook, if there is one.
fn newest(api: &Api) -> Result<Option<i64>, String> {
    let page = api.send(&Call::get("/api/v1/webhooks").query("limit", Some(1)))?;
    let webhooks = page["webhooks"].as_array().ok_or_else(|| {
        format!(
            "{} didn't answer like an Unmissed server. Check the address.",
            api.server
        )
    })?;

    Ok(webhooks.first().and_then(|webhook| webhook["id"].as_i64()))
}

/// Sends the call, waiting out the resend rate limit rather than stopping partway through.
fn send_waiting(api: &Api, call: &Call, out: &mut Output) -> Result<Value, String> {
    for _ in 0..10 {
        match api.send(call) {
            Err(failure) if failure.status == Some(429) => {
                let seconds = failure.retry_after.unwrap_or(10).max(1);
                if !out.json {
                    eprintln!("Waiting {} for the rate limit...", count(seconds, "second"));
                }
                thread::sleep(Duration::from_secs(seconds));
            }
            result => return result.map_err(String::from),
        }
    }

    Err("The server kept asking the CLI to slow down. Try again in a few minutes.".to_owned())
}

/// "1 webhook matches", "2 webhooks match".
fn matching(n: u64) -> String {
    let verb = if n == 1 { "matches" } else { "match" };
    format!("{} {verb}", count(n, "webhook"))
}

/// A response from an app, on one line and no longer than a line.
fn one_line(text: &str) -> String {
    let text = clean(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    match text.char_indices().nth(200) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::api::Auth;
    use crate::output::testing::{captured, text};
    use crate::test_server::{Reply, TestServer};

    fn api(server: &TestServer) -> Api {
        Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        }
    }

    fn resend_args(status: Option<Status>, yes: bool) -> ResendArgs {
        ResendArgs {
            id: None,
            filters: Filters {
                source: Some("Stripe".into()),
                destination: None,
                since: Some("1h".into()),
                until: None,
            },
            status,
            search: None,
            before: None,
            dry_run: false,
            yes,
        }
    }

    #[test]
    fn lists_webhooks_for_people() {
        let server = TestServer::start(|_| {
            Reply::json(
                200,
                json!({
                    "webhooks": [{
                        "id": 42, "source": {"id": 1, "name": "Stripe"}, "method": "POST",
                        "event_type": "invoice.paid", "content_type": "application/json", "size": 10,
                        "status": "retrying", "rejection": null, "duplicate_of": null,
                        "destinations_count": 1, "delivered_count": 0, "attempts": 2,
                        "next_attempt_at": null, "last_status_code": 500, "created_at": "2026-12-05T12:00:03Z"
                    }],
                    "next_before": 42
                }),
            )
        });
        let (mut out, printed, _) = captured(false, None);

        run(
            &api(&server),
            Command::List(ListArgs {
                filters: Filters {
                    source: Some("Stripe".into()),
                    destination: None,
                    since: Some("1h".into()),
                    until: None,
                },
                status: Some(Status::Retrying),
                search: Some("cus_1".into()),
                before: None,
                limit: 50,
            }),
            &mut out,
        )
        .unwrap();

        assert_eq!(
            text(&printed),
            "ID   RECEIVED             SOURCE  EVENT         STATUS          DELIVERED\n\
             #42  2026-12-05 12:00:03  Stripe  invoice.paid  retrying (500)  0/1\n\
             \nThere are older ones. Add --before 42 to see them.\n"
        );
        let query = &server.requests_to("/api/v1/webhooks")[0].query;
        assert_eq!(query["source"], "Stripe");
        assert_eq!(query["status"], "retrying");
        assert_eq!(query["q"], "cus_1");
        assert_eq!(query["since"], "1h");
    }

    #[test]
    fn json_is_the_servers_answer() {
        let page = json!({"webhooks": [], "next_before": null});
        let answer = page.clone();
        let server = TestServer::start(move |_| Reply::json(200, answer.clone()));
        let (mut out, printed, _) = captured(true, None);

        run(
            &api(&server),
            Command::List(ListArgs {
                filters: Filters {
                    source: None,
                    destination: None,
                    since: None,
                    until: None,
                },
                status: None,
                search: None,
                before: None,
                limit: 10,
            }),
            &mut out,
        )
        .unwrap();

        assert_eq!(serde_json::from_str::<Value>(&text(&printed)).unwrap(), page);
    }

    #[test]
    fn shows_a_webhook_with_a_short_body_and_says_how_to_see_it_all() {
        let server = TestServer::start(|_| {
            Reply::json(
                200,
                json!({
                    "id": 42, "source": {"id": 1, "name": "Stripe"}, "method": "POST",
                    "event_type": "invoice.paid", "content_type": "application/json",
                    "rejection": null, "duplicate_of": null, "created_at": "2026-12-05T12:00:03Z",
                    "headers": [["content-type", "application/json"], ["stripe-signature", "hidden"]],
                    "body": {"encoding": "text", "content": "{\"id\":\"evt_1\u{1b}[2J\"}", "size": 9000, "truncated": true},
                    "destinations": [{"id": 3, "url": "https://app.example.com/…", "matches": true}],
                    "deliveries": [{
                        "id": 9, "destination_id": 3, "url": "https://app.example.com/…", "status": "retrying",
                        "attempts_count": 2, "next_attempt_at": "2026-12-05T12:30:00Z", "delivered_at": null,
                        "last_status_code": 500, "last_error": null,
                        "attempts": [{"number": 2, "status_code": 500, "error": null, "response_body": "Undefined index:\n customer", "duration_ms": 12, "created_at": "2026-12-05T12:05:00Z"}]
                    }]
                }),
            )
        });
        let (mut out, printed, _) = captured(false, None);

        run(&api(&server), Command::Show { id: 42, full: false }, &mut out).unwrap();

        let shown = text(&printed);
        assert!(
            shown.starts_with("Webhook #42 from Stripe\nReceived  2026-12-05 12:00:03\n"),
            "{shown}"
        );
        assert!(shown.contains("  stripe-signature: hidden\n"), "{shown}");
        assert!(
            shown.contains("Body, the first 18 bytes of 8.8 KB. Add --full for all of it.\n"),
            "{shown}"
        );
        // A body can't send escape codes to the terminal, or pass for the CLI's own lines.
        assert!(shown.contains("\n  {\"id\":\"evt_1\\u{1b}[2J\"}\n"), "{shown}");
        assert!(
            shown.contains("  Destination #3 https://app.example.com/…  retrying  2 attempts, last answered 500, next try 2026-12-05 12:30:00\n"),
            "{shown}"
        );
        assert!(
            shown.contains("    Last response: Undefined index: customer\n"),
            "{shown}"
        );
        assert!(!server.requests_to("/api/v1/webhooks/42")[0].query.contains_key("body"));

        let (mut out, _, _) = captured(false, None);
        run(&api(&server), Command::Show { id: 42, full: true }, &mut out).unwrap();
        assert_eq!(server.requests_to("/api/v1/webhooks/42")[1].query["body"], "full");
    }

    #[test]
    fn summarizes_failures() {
        let server = TestServer::start(|_| {
            Reply::json(
                200,
                json!({"failures": [{
                    "destination_id": 3, "url": "https://app.example.com/…", "status_code": 500, "error": null,
                    "count": 42, "retrying": 40, "gave_up": 2, "sample_webhook_id": 1093,
                    "sample_response": "Undefined index: customer", "last_failed_at": "2026-12-05T12:00:00Z"
                }]}),
            )
        });
        let (mut out, printed, _) = captured(false, None);

        run(
            &api(&server),
            Command::Failures {
                filters: Filters {
                    source: None,
                    destination: None,
                    since: None,
                    until: None,
                },
            },
            &mut out,
        )
        .unwrap();

        assert_eq!(
            text(&printed),
            "42 webhooks to destination #3 https://app.example.com/… answered 500\n\
             \x20 40 still being retried, 2 given up on. Last failed 2026-12-05 12:00:00.\n\
             \x20 See one: unmissed webhooks show 1093\n\
             \x20 It answered: Undefined index: customer\n"
        );
    }

    #[test]
    fn resends_one_webhook() {
        let server =
            TestServer::start(|_| Reply::json(202, json!({"destination_ids": [3], "message": "Resend queued."})));
        let (mut out, printed, _) = captured(false, None);
        let mut args = resend_args(None, false);
        args.id = Some(42);
        args.filters = Filters {
            source: None,
            destination: Some(3),
            since: None,
            until: None,
        };

        run(&api(&server), Command::Resend(args), &mut out).unwrap();

        assert_eq!(text(&printed), "Resending webhook #42 to destination #3.\n");
        assert_eq!(
            server.requests_to("/api/v1/webhooks/42/resends")[0].query["destination"],
            "3"
        );

        // Filters only narrow a bulk resend, so with an id they'd be quietly ignored.
        let mut args = resend_args(None, false);
        args.id = Some(42);
        let error = run(&api(&server), Command::Resend(args), &mut out).unwrap_err();
        assert_eq!(
            error,
            "To resend webhook #42, pass only its id and --destination. To resend many, leave out the id."
        );
    }

    /// A bulk resend endpoint holding `matching` webhooks, capped at 1,000 a request.
    fn bulk_server(matching: u64) -> TestServer {
        let sent = Arc::new(Mutex::new(0u64));
        TestServer::start(move |request| {
            if request.path == "/api/v1/webhooks" {
                return Reply::json(200, json!({"webhooks": [{"id": 4999}], "next_before": 4999}));
            }
            if request.query["dry_run"] == "true" {
                return Reply::json(
                    200,
                    json!({"dry_run": true, "matched": matching, "resent": 0, "capped": matching > 1000, "limit": 1000, "next_before": null, "message": ""}),
                );
            }
            let mut sent = sent.lock().unwrap();
            let left = matching - *sent;
            let now = left.min(1000);
            *sent += now;
            let capped = left > 1000;
            Reply::json(
                202,
                json!({"dry_run": false, "matched": left, "resent": now, "capped": capped, "limit": 1000, "next_before": if capped { json!(5000 - *sent) } else { json!(null) }, "message": ""}),
            )
        })
    }

    #[test]
    fn a_bulk_resend_counts_asks_and_keeps_going_past_the_cap() {
        let server = bulk_server(2204);
        let (mut out, printed, asked) = captured(false, Some(true));

        run(
            &api(&server),
            Command::Resend(resend_args(Some(Status::Failed), false)),
            &mut out,
        )
        .unwrap();

        assert_eq!(*asked.borrow(), ["Resend 2,204 webhooks?"]);
        assert_eq!(
            text(&printed),
            "2,204 webhooks match.\nResent 1,000 webhooks so far...\nResent 2,000 webhooks so far...\nResent 2,204 webhooks.\n"
        );
        let requests = server.requests_to("/api/v1/resends");
        let befores: Vec<Option<&str>> = requests
            .iter()
            .map(|request| request.query.get("before").map(String::as_str))
            .collect();
        // Pinned to the newest webhook when it started, so new arrivals aren't resent too.
        assert_eq!(befores, [Some("5000"), Some("5000"), Some("4000"), Some("3000")]);
        assert!(
            requests
                .iter()
                .all(|request| request.query["status"] == "failed" && request.query["source"] == "Stripe")
        );
    }

    #[test]
    fn saying_no_resends_nothing() {
        let server = bulk_server(12);
        let (mut out, printed, _) = captured(false, Some(false));

        run(
            &api(&server),
            Command::Resend(resend_args(Some(Status::Failed), false)),
            &mut out,
        )
        .unwrap();

        assert_eq!(text(&printed), "12 webhooks match.\nNothing was resent.\n");
        assert_eq!(server.requests_to("/api/v1/resends").len(), 1);
        assert_eq!(server.requests_to("/api/v1/webhooks")[0].query["limit"], "1");
    }

    #[test]
    fn without_a_terminal_a_bulk_resend_needs_yes() {
        let server = bulk_server(12);
        let (mut out, _, _) = captured(false, None);

        let error = run(
            &api(&server),
            Command::Resend(resend_args(Some(Status::Failed), false)),
            &mut out,
        )
        .unwrap_err();
        assert_eq!(error, "Add --yes to go ahead without being asked.");
        assert_eq!(server.requests_to("/api/v1/resends").len(), 1);

        let (mut out, printed, asked) = captured(true, None);
        run(
            &api(&server),
            Command::Resend(resend_args(Some(Status::Failed), true)),
            &mut out,
        )
        .unwrap();
        assert!(asked.borrow().is_empty());
        let summary: Value = serde_json::from_str(&text(&printed)).unwrap();
        assert_eq!(summary["resent"], 12);
        assert_eq!(summary["batches"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_bulk_resend_needs_a_status() {
        let server = bulk_server(12);
        let (mut out, _, _) = captured(false, None);

        let error = run(&api(&server), Command::Resend(resend_args(None, true)), &mut out).unwrap_err();

        assert!(
            error.starts_with("Pass a webhook id to resend one, or --status to resend many"),
            "{error}"
        );
        assert!(server.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn a_dry_run_only_counts() {
        let server = bulk_server(1);
        let (mut out, printed, asked) = captured(false, Some(true));
        let mut args = resend_args(Some(Status::Failed), false);
        args.dry_run = true;

        run(&api(&server), Command::Resend(args), &mut out).unwrap();

        assert_eq!(text(&printed), "1 webhook matches. Nothing was resent.\n");
        assert!(asked.borrow().is_empty());
    }
}
