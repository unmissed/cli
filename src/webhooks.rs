//! `unmissed webhooks`: find webhooks, see how they went, and resend them.

use std::thread;
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use jiff::Timestamp;
use serde_json::{Value, json};

use crate::api::{Api, Call};
use crate::ids;
use crate::output::{Output, clean, count, or_dash, size, table, thousands};

/// The lowest webhook ID there can be.
const NO_WEBHOOK: &str = "wh_00000000000000000000000000";
/// Where the server stops counting a bulk resend's matches.
const MAX_COUNTED: u64 = 100_000;

#[derive(Subcommand)]
pub enum Command {
    /// List and search webhooks, newest first.
    List(ListArgs),
    /// Show one webhook: its headers, body and every delivery.
    Show {
        /// The webhook's ID, like wh_….
        id: String,
        /// The whole body. Without it, the first 4 KB.
        #[arg(long)]
        full: bool,
    },
    /// What's failing, grouped by destination and response.
    Failures {
        #[command(flatten)]
        filters: Filters,
    },
    /// Resend one webhook by ID, or many with --status and other filters.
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
    /// Only this source's webhooks, by name or ID.
    #[arg(long)]
    source: Option<String>,
    /// Only webhooks sent to this destination, by ID.
    #[arg(long)]
    destination: Option<String>,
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
    /// Text in the body or headers, or a webhook ID.
    #[arg(long, short = 'q')]
    search: Option<String>,
    /// Only webhooks older than this webhook ID, for the next page.
    #[arg(long)]
    before: Option<String>,
    /// How many to list, up to 100.
    #[arg(long, default_value_t = 50)]
    limit: u32,
}

#[derive(Args)]
pub struct ResendArgs {
    /// The webhook to resend. Leave it out to resend every webhook matching --status and the filters.
    id: Option<String>,
    #[command(flatten)]
    filters: Filters,
    /// Which webhooks to resend, like failed.
    #[arg(long, value_enum)]
    status: Option<Status>,
    /// Text in the body or headers.
    #[arg(long, short = 'q')]
    search: Option<String>,
    /// Only webhooks older than this webhook ID.
    #[arg(long)]
    before: Option<String>,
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
        Command::Show { id, full } => show(api, &id, full, out),
        Command::Failures { filters } => failures(api, filters, out),
        Command::Resend(args) => match args.id.clone() {
            Some(id) => resend_one(api, &id, args, out),
            None => resend_many(api, args, out),
        },
    }
}

/// Checks a `--before` webhook ID, when there is one.
fn check_before(before: Option<&str>) -> Result<(), String> {
    before.map_or(Ok(()), |before| ids::check(before, ids::WEBHOOK))
}

impl Filters {
    fn check(&self) -> Result<(), String> {
        self.destination
            .as_deref()
            .map_or(Ok(()), |destination| ids::check(destination, ids::DESTINATION))
    }

    fn apply(&self, call: Call) -> Call {
        call.query("source", self.source.as_deref())
            .query("destination", self.destination.as_deref())
            .query("since", self.since.as_deref())
            .query("until", self.until.as_deref())
    }
}

fn list(api: &Api, args: ListArgs, out: &mut Output) -> Result<(), String> {
    args.filters.check()?;
    check_before(args.before.as_deref())?;
    let call = args
        .filters
        .apply(Call::get("/api/v1/webhooks"))
        .query("status", args.status.map(Status::name))
        .query("q", args.search.as_deref())
        .query("before", args.before.as_deref())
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
                or_dash(&webhook["id"]),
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

    if let Some(next) = page["next_before"].as_str() {
        out.line(format!(
            "\nThere are older ones. Add --before {} to see them.",
            clean(next)
        ));
    }

    Ok(())
}

fn show(api: &Api, id: &str, full: bool, out: &mut Output) -> Result<(), String> {
    ids::check(id, ids::WEBHOOK)?;
    let call = Call::get(format!("/api/v1/webhooks/{id}"))
        .query("body", full.then_some("full"))
        .about(format!("webhook {id}"));
    let webhook = api.send(&call)?;
    if out.json {
        out.print_json(&webhook);
        return Ok(());
    }

    out.line(format!("Webhook {id} from {}", or_dash(&webhook["source"]["name"])));
    out.line(format!(
        "Received  {}",
        out.time(webhook["created_at"].as_str().unwrap_or_default())
    ));
    out.line(format!("Method    {}", or_dash(&webhook["method"])));
    out.line(format!("Event     {}", or_dash(&webhook["event_type"])));
    if let Some(rejection) = webhook["rejection"].as_str() {
        out.line(format!("Rejected  {}", clean(rejection)));
    }
    if let Some(original) = webhook["duplicate_of"].as_str() {
        out.line(format!("Copy of   {}", clean(original)));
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
            "  Destination {} {}  {}  {}",
            or_dash(&delivery["destination_id"]),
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
    filters.check()?;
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
            "{} to destination {} {} {how}",
            count(group["count"].as_u64().unwrap_or(0), "webhook"),
            or_dash(&group["destination_id"]),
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
            or_dash(&group["sample_webhook_id"])
        ));
        if let Some(response) = group["sample_response"].as_str().filter(|body| !body.is_empty()) {
            out.line(format!("  It answered: {}", one_line(response)));
        }
    }

    Ok(())
}

fn resend_one(api: &Api, id: &str, args: ResendArgs, out: &mut Output) -> Result<(), String> {
    ids::check(id, ids::WEBHOOK)?;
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
            "To resend webhook {id}, pass only its ID and --destination. To resend many, leave out the ID."
        ));
    }
    filters.check()?;
    let call = Call::post(format!("/api/v1/webhooks/{id}/resends"))
        .query("destination", filters.destination.as_deref())
        .about(format!("webhook {id}"));
    let resent = api.send(&call)?;
    if out.json {
        out.print_json(&resent);
        return Ok(());
    }

    let destinations: Vec<String> = resent["destination_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .map(or_dash)
        .collect();
    out.line(match destinations.as_slice() {
        [one] => format!("Resending webhook {id} to destination {one}."),
        many => format!(
            "Resending webhook {id} to {}: {}.",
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
            "Pass a webhook ID to resend one, or --status to resend many, like `unmissed webhooks resend --status failed --since 1h`."
                .to_owned(),
        );
    };
    args.filters.check()?;
    check_before(args.before.as_deref())?;
    // Pinned to the webhooks there are now, so ones arriving while the person decides aren't
    // sent too. The pin also gives the time on the server's clock.
    let spans = [&args.filters.since, &args.filters.until]
        .into_iter()
        .flatten()
        .any(|at| span_seconds(at).is_some());
    let (newest, server_now) = if args.before.is_none() || spans {
        pin(api)?
    } else {
        (NO_WEBHOOK.to_owned(), None)
    };
    let pinned = args.before.clone().unwrap_or(newest);
    // The server measures a span like 1h from each request, so the count, every batch and the
    // command that resends the rest would each see a different window. Measure it once, from the
    // server's clock.
    let started = server_now.unwrap_or_else(Timestamp::now);
    let filters = Filters {
        source: args.filters.source.clone(),
        destination: args.filters.destination.clone(),
        since: args.filters.since.as_deref().map(|since| absolute(since, started)),
        until: args.filters.until.as_deref().map(|until| absolute(until, started)),
    };
    let call = |before: &str, dry_run: bool| {
        filters
            .apply(Call::post("/api/v1/resends"))
            .query("status", Some(status.name()))
            .query("q", args.search.as_deref())
            .query("before", Some(before))
            .query("dry_run", Some(dry_run))
    };

    let preview = send_waiting(api, &call(&pinned, true), out)?;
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
    if !out.confirm(&format!("Resend {}?", webhooks(matched)), args.yes)? {
        out.line("Nothing was resent.");
        return Ok(());
    }

    let mut before = pinned;
    let mut resent = 0;
    let mut batches = Vec::new();
    loop {
        let batch = match send_waiting(api, &call(&before, false), out) {
            Ok(batch) => batch,
            // Running the same command again would resend the batches that already went, so say
            // how to pick up from the one that failed instead.
            Err(error) if !batches.is_empty() => {
                let command = resume_command(&api.server, &args, &filters, status, &before, out.json);
                if out.json {
                    out.print_json(&json!({
                        "matched": matched,
                        "resent": resent,
                        "batches": batches,
                        "error": error,
                        "next_before": before,
                        "continue": command,
                    }));
                }
                return Err(format!(
                    "{error}\nResent {} before the error. The batch that failed may have gone too. To resend the rest, run:\n\n  {command}",
                    count(resent, "webhook")
                ));
            }
            Err(error) => return Err(error),
        };
        resent += batch["resent"].as_u64().unwrap_or(0);
        let capped = batch["capped"] == true;
        // The next batch's start is sent back to the server and printed in the command that
        // resends the rest, so it has to be a webhook ID. It must also come before this batch's
        // start, or the loop would resend the same webhooks again and again.
        let next = batch["next_before"]
            .as_str()
            .filter(|next| ids::check(next, ids::WEBHOOK).is_ok() && *next < before.as_str())
            .map(str::to_owned);
        batches.push(batch);
        if !capped {
            break;
        }

        let Some(next) = next else {
            let error = format!(
                "{} didn't give an older webhook ID for the next batch to start from, so the resend stopped. Check the address, or update the server: https://unmissed.dev/docs/upgrade",
                api.server
            );
            if out.json {
                out.print_json(&json!({
                    "matched": matched,
                    "resent": resent,
                    "batches": batches,
                    "error": error,
                }));
            }
            return Err(format!(
                "{error}\nResent {} before it stopped. Running this command again would resend those too.",
                count(resent, "webhook")
            ));
        };
        if !out.json {
            out.line(format!("Resent {} so far...", count(resent, "webhook")));
        }
        before = next;
    }

    if out.json {
        out.print_json(&json!({ "matched": matched, "resent": resent, "batches": batches }));
    } else {
        out.line(format!("Resent {}.", count(resent, "webhook")));
    }

    Ok(())
}

/// The command that resends what's left of a bulk resend: the same server and filters, from
/// `before` on. The server is always there, since a different default one would resend that
/// server's webhooks instead, maybe with --yes.
fn resume_command(
    server: &str,
    args: &ResendArgs,
    filters: &Filters,
    status: Status,
    before: &str,
    json: bool,
) -> String {
    let mut words = vec!["unmissed webhooks resend".to_owned()];
    let flags = [
        ("--server", Some(server)),
        ("--status", Some(status.name())),
        ("--source", filters.source.as_deref()),
        ("--destination", filters.destination.as_deref()),
        ("--since", filters.since.as_deref()),
        ("--until", filters.until.as_deref()),
        ("--search", args.search.as_deref()),
        ("--before", Some(before)),
    ];
    // Joined with = so a value starting with a dash isn't read as another option.
    for (flag, value) in flags {
        if let Some(value) = value {
            words.push(format!("{flag}={}", shell_quote(value)));
        }
    }
    if args.yes {
        words.push("--yes".to_owned());
    }
    if json {
        words.push("--json".to_owned());
    }
    words.join(" ")
}

/// A span like 30m, 1h or 7d as the time it was that long before `now`. Anything else, like a
/// time already, stays as it is.
fn absolute(at: &str, now: Timestamp) -> String {
    span_seconds(at)
        .and_then(|seconds| Timestamp::from_second(now.as_second() - seconds).ok())
        .map_or_else(|| at.trim().to_owned(), |then| then.to_string())
}

/// How long a span like 30m, 1h or 7d is, in seconds. Only spans the server takes count, so one
/// it would turn away, like 0h, still gets turned away rather than becoming a time it takes.
fn span_seconds(at: &str) -> Option<i64> {
    const MOST_DAYS: i64 = 3650;
    let at = at.trim();
    let (seconds, most) = match at.chars().last()? {
        'm' => (60, MOST_DAYS * 24 * 60),
        'h' => (60 * 60, MOST_DAYS * 24),
        'd' => (24 * 60 * 60, MOST_DAYS),
        _ => return None,
    };
    let digits = &at[..at.len() - 1];
    let n: i64 = digits.parse().ok()?;
    (digits.bytes().all(|b| b.is_ascii_digit()) && (1..=most).contains(&n)).then_some(n * seconds)
}

/// Quotes a value for the shell, when it needs it.
fn shell_quote(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.:/@+,=".contains(c));
    if plain {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

/// The ID just past the newest webhook, so everything before it is every webhook there is now,
/// and the time on the server's clock, when it said.
fn pin(api: &Api) -> Result<(String, Option<Timestamp>), String> {
    let unexpected = || {
        format!(
            "{} didn't answer like an Unmissed server. Check the address.",
            api.server
        )
    };
    let (page, now) = api.send_dated(&Call::get("/api/v1/webhooks").query("limit", Some(1)))?;
    let webhooks = page["webhooks"].as_array().ok_or_else(unexpected)?;

    let newest = match webhooks.first() {
        Some(webhook) => webhook["id"]
            .as_str()
            .filter(|id| ids::check(id, ids::WEBHOOK).is_ok())
            .and_then(ids::next)
            .ok_or_else(unexpected)?,
        // With no webhooks yet, nothing is older than the lowest ID there can be.
        None => NO_WEBHOOK.to_owned(),
    };
    Ok((newest, now))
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

/// "1 webhook matches", "2 webhooks match", "More than 100,000 webhooks match".
fn matching(n: u64) -> String {
    match n {
        1 => "1 webhook matches".to_owned(),
        n if n >= MAX_COUNTED => format!("More than {} webhooks match", thousands(MAX_COUNTED)),
        n => format!("{} match", count(n, "webhook")),
    }
}

/// How many webhooks a bulk resend matched. The server stops counting at [`MAX_COUNTED`], so
/// that many means at least that many.
fn webhooks(matched: u64) -> String {
    if matched >= MAX_COUNTED {
        format!("more than {} webhooks", thousands(MAX_COUNTED))
    } else {
        count(matched, "webhook")
    }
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

    use clap::Parser;

    use super::*;
    use crate::api::Auth;
    use crate::output::testing::{captured, text};
    use crate::test_server::{Reply, TestServer};

    const STRIPE: &str = "src_01m8qtdwp0f6z8p94yf18m8tf0";
    const BILLING: &str = "dst_01m8qtdxn8fej9xaw69mkc37sz";
    const WEBHOOK: &str = "wh_01m8tg8fsmeegv9dm2v41zzgs0";

    fn api(server: &TestServer) -> Api {
        Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        }
    }

    /// A webhook ID ending in `n`, so tests can count down through them.
    fn webhook_id(n: u64) -> String {
        format!("wh_{n:0>26}")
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
                        "id": WEBHOOK, "source": {"id": STRIPE, "name": "Stripe"}, "method": "POST",
                        "event_type": "invoice.paid", "content_type": "application/json", "size": 10,
                        "status": "retrying", "rejection": null, "duplicate_of": null,
                        "destinations_count": 1, "delivered_count": 0, "attempts": 2,
                        "next_attempt_at": null, "last_status_code": 500, "created_at": "2026-12-05T12:00:03Z"
                    }],
                    "next_before": WEBHOOK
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
            format!(
                "ID                             RECEIVED             SOURCE  EVENT         STATUS          DELIVERED\n\
                 {WEBHOOK}  2026-12-05 12:00:03  Stripe  invoice.paid  retrying (500)  0/1\n\
                 \nThere are older ones. Add --before {WEBHOOK} to see them.\n"
            )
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
                    "id": WEBHOOK, "source": {"id": STRIPE, "name": "Stripe"}, "method": "POST",
                    "event_type": "invoice.paid", "content_type": "application/json",
                    "rejection": null, "duplicate_of": "wh_01m8tg8fsmeegv9dm2v41zzgrz", "created_at": "2026-12-05T12:00:03Z",
                    "headers": [["content-type", "application/json"], ["stripe-signature", "hidden"]],
                    "body": {"encoding": "text", "content": "{\"id\":\"evt_1\u{1b}[2J\"}", "size": 9000, "truncated": true},
                    "destinations": [{"id": BILLING, "url": "https://app.example.com/…", "matches": true}],
                    "deliveries": [{
                        "id": "dlv_01m8tg8fsmeegv9dm2v41zzgs0", "destination_id": BILLING, "url": "https://app.example.com/…", "status": "retrying",
                        "attempts_count": 2, "next_attempt_at": "2026-12-05T12:30:00Z", "delivered_at": null,
                        "last_status_code": 500, "last_error": null,
                        "attempts": [{"number": 2, "status_code": 500, "error": null, "response_body": "Undefined index:\n customer", "duration_ms": 12, "created_at": "2026-12-05T12:05:00Z"}]
                    }]
                }),
            )
        });
        let (mut out, printed, _) = captured(false, None);

        run(
            &api(&server),
            Command::Show {
                id: WEBHOOK.into(),
                full: false,
            },
            &mut out,
        )
        .unwrap();

        let shown = text(&printed);
        assert!(
            shown.starts_with(&format!(
                "Webhook {WEBHOOK} from Stripe\nReceived  2026-12-05 12:00:03\n"
            )),
            "{shown}"
        );
        assert!(shown.contains("Copy of   wh_01m8tg8fsmeegv9dm2v41zzgrz\n"), "{shown}");
        assert!(shown.contains("  stripe-signature: hidden\n"), "{shown}");
        assert!(
            shown.contains("Body, the first 18 bytes of 8.8 KB. Add --full for all of it.\n"),
            "{shown}"
        );
        // A body can't send escape codes to the terminal, or pass for the CLI's own lines.
        assert!(shown.contains("\n  {\"id\":\"evt_1\\u{1b}[2J\"}\n"), "{shown}");
        assert!(
            shown.contains(&format!("  Destination {BILLING} https://app.example.com/…  retrying  2 attempts, last answered 500, next try 2026-12-05 12:30:00\n")),
            "{shown}"
        );
        assert!(
            shown.contains("    Last response: Undefined index: customer\n"),
            "{shown}"
        );
        let path = format!("/api/v1/webhooks/{WEBHOOK}");
        assert!(!server.requests_to(&path)[0].query.contains_key("body"));

        let (mut out, _, _) = captured(false, None);
        run(
            &api(&server),
            Command::Show {
                id: WEBHOOK.into(),
                full: true,
            },
            &mut out,
        )
        .unwrap();
        assert_eq!(server.requests_to(&path)[1].query["body"], "full");
    }

    #[test]
    fn summarizes_failures() {
        let server = TestServer::start(|_| {
            Reply::json(
                200,
                json!({"failures": [{
                    "destination_id": BILLING, "url": "https://app.example.com/…", "status_code": 500, "error": null,
                    "count": 42, "retrying": 40, "gave_up": 2, "sample_webhook_id": WEBHOOK,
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
            format!(
                "42 webhooks to destination {BILLING} https://app.example.com/… answered 500\n\
                 \x20 40 still being retried, 2 given up on. Last failed 2026-12-05 12:00:00.\n\
                 \x20 See one: unmissed webhooks show {WEBHOOK}\n\
                 \x20 It answered: Undefined index: customer\n"
            )
        );
    }

    #[test]
    fn resends_one_webhook() {
        let server =
            TestServer::start(|_| Reply::json(202, json!({"destination_ids": [BILLING], "message": "Resend queued."})));
        let (mut out, printed, _) = captured(false, None);
        let mut args = resend_args(None, false);
        args.id = Some(WEBHOOK.into());
        args.filters = Filters {
            source: None,
            destination: Some(BILLING.into()),
            since: None,
            until: None,
        };

        run(&api(&server), Command::Resend(args), &mut out).unwrap();

        assert_eq!(
            text(&printed),
            format!("Resending webhook {WEBHOOK} to destination {BILLING}.\n")
        );
        assert_eq!(
            server.requests_to(&format!("/api/v1/webhooks/{WEBHOOK}/resends"))[0].query["destination"],
            BILLING
        );

        // Filters only narrow a bulk resend, so with an ID they'd be quietly ignored.
        let mut args = resend_args(None, false);
        args.id = Some(WEBHOOK.into());
        let error = run(&api(&server), Command::Resend(args), &mut out).unwrap_err();
        assert_eq!(
            error,
            format!(
                "To resend webhook {WEBHOOK}, pass only its ID and --destination. To resend many, leave out the ID."
            )
        );
    }

    #[test]
    fn a_wrong_or_mistyped_id_is_caught_before_asking_the_server() {
        let server = TestServer::start(|_| Reply::json(200, json!({})));
        let (mut out, _, _) = captured(false, None);

        let error = run(
            &api(&server),
            Command::Show {
                id: "42".into(),
                full: false,
            },
            &mut out,
        )
        .unwrap_err();
        assert_eq!(error, "That isn't a webhook ID. Pass one like wh_…");

        let mut args = resend_args(None, false);
        args.id = Some(STRIPE.into());
        let error = run(&api(&server), Command::Resend(args), &mut out).unwrap_err();
        assert_eq!(error, "That's a source ID. Pass a webhook ID, like wh_…");

        let mut args = resend_args(Some(Status::Failed), true);
        args.filters.destination = Some(WEBHOOK.into());
        let error = run(&api(&server), Command::Resend(args), &mut out).unwrap_err();
        assert_eq!(error, "That's a webhook ID. Pass a destination ID, like dst_…");

        let error = run(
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
                before: Some("wh_42".into()),
                limit: 50,
            }),
            &mut out,
        )
        .unwrap_err();
        assert_eq!(error, "That isn't a webhook ID. Pass one like wh_…");

        assert!(server.requests.lock().unwrap().is_empty());
    }

    /// A server that can't find `webhook` and has no source by the ID given. `older` is from
    /// before prefixed IDs: it doesn't know the header saying the CLI reads them, so it asks who's
    /// calling, where a newer one turns away a CLI without it.
    fn server_without(older: bool) -> TestServer {
        TestServer::start(move |request| match request.headers.get("unmissed-ids") {
            None if older => Reply::json(401, json!({"message": "Unauthenticated."})),
            None => Reply::json(426, json!({"message": "Update the Unmissed CLI to use this server."})),
            Some(_) if request.path == "/api/v1/webhooks" => Reply::json(
                422,
                json!({"message": "There's no source with that name or id.", "errors": {"source": ["There's no source with that name or id."]}}),
            ),
            Some(_) => Reply::json(404, json!({"message": "Not Found"})),
        })
    }

    #[test]
    fn an_id_a_server_from_before_prefixed_ids_cant_find_says_to_update_it() {
        let show = || Command::Show {
            id: WEBHOOK.into(),
            full: false,
        };
        let list = || {
            Command::List(ListArgs {
                filters: Filters {
                    source: Some(STRIPE.into()),
                    destination: None,
                    since: None,
                    until: None,
                },
                status: None,
                search: None,
                before: None,
                limit: 50,
            })
        };
        let resend = || {
            let mut args = resend_args(None, false);
            args.id = Some(WEBHOOK.into());
            args.filters.source = None;
            args.filters.since = None;
            Command::Resend(args)
        };
        let (mut out, _, _) = captured(false, None);

        let older = server_without(true);
        for command in [show(), list(), resend()] {
            assert_eq!(
                run(&api(&older), command, &mut out).unwrap_err(),
                crate::api::OLDER_SERVER
            );
        }
        // Asked who's calling once for each, without the token.
        let asked = older.requests_to("/api/v1/sources");
        assert_eq!(asked.len(), 3);
        assert!(asked.iter().all(|request| request.bearer().is_none()));

        let current = server_without(false);
        assert_eq!(
            run(&api(&current), show(), &mut out).unwrap_err(),
            format!("There's no webhook {WEBHOOK}. It may have been deleted.")
        );
        assert_eq!(
            run(&api(&current), list(), &mut out).unwrap_err(),
            "--source: There's no source with that name or id."
        );
        assert_eq!(
            run(&api(&current), resend(), &mut out).unwrap_err(),
            format!("There's no webhook {WEBHOOK}. It may have been deleted.")
        );
    }

    /// A bulk resend endpoint holding `matching` webhooks, capped at 1,000 a request.
    fn bulk_server(matching: u64) -> TestServer {
        bulk_server_failing_after(matching, u64::MAX)
    }

    /// Like `bulk_server`, but it breaks once `batches` batches have gone.
    fn bulk_server_failing_after(matching: u64, batches: u64) -> TestServer {
        let sent = Arc::new(Mutex::new(0u64));
        let done = Arc::new(Mutex::new(0u64));
        TestServer::start(move |request| {
            if request.path == "/api/v1/webhooks" {
                return Reply::json(
                    200,
                    json!({"webhooks": [{"id": webhook_id(4999)}], "next_before": webhook_id(4999)}),
                );
            }
            if request.query["dry_run"] == "true" {
                return Reply::json(
                    200,
                    json!({"dry_run": true, "matched": matching, "resent": 0, "capped": matching > 1000, "limit": 1000, "next_before": null, "message": ""}),
                );
            }
            let mut done = done.lock().unwrap();
            if *done == batches {
                return Reply::json(500, json!({"message": "Server Error"}));
            }
            *done += 1;
            let mut sent = sent.lock().unwrap();
            let left = matching - *sent;
            let now = left.min(1000);
            *sent += now;
            let capped = left > 1000;
            Reply::json(
                202,
                json!({"dry_run": false, "matched": left, "resent": now, "capped": capped, "limit": 1000, "next_before": if capped { json!(webhook_id(5000 - *sent)) } else { json!(null) }, "message": ""}),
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
        let befores: Vec<&str> = requests
            .iter()
            .map(|request| request.query["before"].as_str())
            .collect();
        // Pinned just past the newest webhook when it started, so new arrivals aren't resent too.
        // IDs count in base32, so the one after ...4999 is ...499a.
        let pinned = "wh_0000000000000000000000499a";
        assert_eq!(
            befores,
            [pinned, pinned, webhook_id(4000).as_str(), webhook_id(3000).as_str()]
        );
        assert!(
            requests
                .iter()
                .all(|request| request.query["status"] == "failed" && request.query["source"] == "Stripe")
        );
    }

    #[test]
    fn a_bulk_resend_that_breaks_partway_says_what_went_and_how_to_resend_the_rest() {
        let server = bulk_server_failing_after(2204, 2);
        let (mut out, printed, _) = captured(false, Some(true));
        let mut args = resend_args(Some(Status::Failed), false);
        args.filters.since = Some("2026-12-05T09:00:00Z".into());
        args.search = Some("cus 1".into());

        let error = run(&api(&server), Command::Resend(args), &mut out).unwrap_err();

        assert_eq!(
            text(&printed),
            "2,204 webhooks match.\nResent 1,000 webhooks so far...\nResent 2,000 webhooks so far...\n"
        );
        assert_eq!(
            error,
            format!(
                "{url} had a problem (500). Try again in a moment.\n\
                 Resent 2,000 webhooks before the error. The batch that failed may have gone too. To resend the rest, run:\n\n  \
                 unmissed webhooks resend --server={url} --status=failed --source=Stripe --since=2026-12-05T09:00:00Z --search='cus 1' --before={}",
                webhook_id(3000),
                url = server.url,
            )
        );
        // Two batches went, and the third broke.
        assert_eq!(server.requests_to("/api/v1/resends").len(), 4);
    }

    /// A bulk resend endpoint over webhooks ...2796 to ...4999 that picks them by `before`, like
    /// the server does, and breaks once, on the `breaks_on`th batch. Gives every ID it resent.
    fn selecting_server(breaks_on: u64) -> (TestServer, Arc<Mutex<Vec<String>>>) {
        let resent = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&resent);
        let batches = Arc::new(Mutex::new(0u64));
        let server = TestServer::start(move |request| {
            if request.path == "/api/v1/webhooks" {
                // A week behind the real time, so a span measured on the CLI's clock shows.
                return Reply::json(
                    200,
                    json!({"webhooks": [{"id": webhook_id(4999)}], "next_before": null}),
                )
                .header("date", "Tue, 01 Dec 2026 12:00:00 GMT");
            }
            let before = &request.query["before"];
            let older: Vec<String> = (2796..5000).rev().map(webhook_id).filter(|id| id < before).collect();
            if request.query["dry_run"] == "true" {
                return Reply::json(
                    200,
                    json!({"dry_run": true, "matched": older.len(), "resent": 0, "capped": older.len() > 1000, "limit": 1000, "next_before": null, "message": ""}),
                );
            }
            let mut batches = batches.lock().unwrap();
            *batches += 1;
            if *batches == breaks_on {
                return Reply::json(500, json!({"message": "Server Error"}));
            }
            let now: Vec<String> = older.iter().take(1000).cloned().collect();
            let capped = older.len() > 1000;
            resent.lock().unwrap().extend(now.iter().cloned());
            Reply::json(
                202,
                json!({"dry_run": false, "matched": older.len(), "resent": now.len(), "capped": capped, "limit": 1000, "next_before": if capped { json!(now.last()) } else { json!(null) }, "message": ""}),
            )
        });
        (server, log)
    }

    #[test]
    fn running_the_printed_command_resends_only_the_rest() {
        let (server, resent) = selecting_server(2);
        let (mut out, printed, _) = captured(true, None);
        let mut args = resend_args(Some(Status::Failed), true);
        args.search = Some("-error".into());

        let error = run(&api(&server), Command::Resend(args), &mut out).unwrap_err();

        assert!(
            error.contains("Resent 1,000 webhooks before the error. The batch that failed may have gone too."),
            "{error}"
        );
        let summary: Value = serde_json::from_str(&text(&printed)).unwrap();
        assert_eq!(summary["matched"], 2204);
        assert_eq!(summary["resent"], 1000);
        assert_eq!(summary["batches"].as_array().unwrap().len(), 1);
        assert_eq!(summary["next_before"], webhook_id(4000));
        assert!(
            summary["error"]
                .as_str()
                .unwrap()
                .ends_with("had a problem (500). Try again in a moment.")
        );

        // --since 1h was measured once, on the server's clock, so the count, every batch and the
        // command use one time.
        let sinces: Vec<String> = server
            .requests_to("/api/v1/resends")
            .iter()
            .map(|request| request.query["since"].clone())
            .collect();
        assert!(sinces.iter().all(|since| since == "2026-12-01T11:00:00Z"), "{sinces:?}");
        let command = summary["continue"].as_str().unwrap();
        assert_eq!(
            command,
            format!(
                "unmissed webhooks resend --server={} --status=failed --source=Stripe --since={} --search=-error --before={} --yes --json",
                server.url,
                sinces[0],
                webhook_id(4000)
            )
        );

        let cli = crate::Cli::try_parse_from(command.split_whitespace()).unwrap();
        assert_eq!(cli.server.as_deref(), Some(server.url.as_str()));
        let crate::Command::Webhooks(command) = cli.command else {
            panic!("not a webhooks command");
        };
        let (mut out, _, _) = captured(cli.json, None);
        run(&api(&server), command, &mut out).unwrap();

        let resent = resent.lock().unwrap();
        let mut once = resent.clone();
        once.sort();
        once.dedup();
        assert_eq!(once.len(), resent.len(), "some went twice");
        assert_eq!(resent.len(), 2204);
        // The printed command has --before and a time, so it needs no pin of its own.
        assert_eq!(server.requests_to("/api/v1/webhooks").len(), 1);
        // This server picks by `before` alone, so check the other filters reached it each time.
        let requests = server.requests_to("/api/v1/resends");
        // A count and two batches each time.
        assert_eq!(requests.len(), 6);
        assert!(requests.iter().all(|request| {
            request.query["q"] == "-error"
                && request.query["source"] == "Stripe"
                && request.query["status"] == "failed"
                && request.query["since"] == sinces[0]
        }));
    }

    /// A bulk resend endpoint that says there's more after every batch, and starts the next one
    /// at `next_before`.
    fn cursor_server(next_before: Value) -> TestServer {
        TestServer::start(move |request| {
            if request.path == "/api/v1/webhooks" {
                return Reply::json(
                    200,
                    json!({"webhooks": [{"id": webhook_id(4999)}], "next_before": null}),
                );
            }
            if request.query["dry_run"] == "true" {
                return Reply::json(
                    200,
                    json!({"dry_run": true, "matched": 2204, "resent": 0, "capped": true, "limit": 1000, "next_before": null, "message": ""}),
                );
            }
            Reply::json(
                202,
                json!({"dry_run": false, "matched": 2204, "resent": 1000, "capped": true, "limit": 1000, "next_before": next_before, "message": ""}),
            )
        })
    }

    #[test]
    fn a_bulk_resend_stops_when_the_server_gives_no_webhook_id_to_go_on_from() {
        let pinned = "wh_0000000000000000000000499a";
        for next_before in [
            json!("\u{1b}[2J\u{1b}]0;owned\u{7}"),
            json!(format!("{}\u{9b}2J\u{7f}", webhook_id(4000))),
            json!(format!("{}\u{1b}[2J", webhook_id(4000))),
            json!(format!("{}' ; rm -rf ~ '", webhook_id(4000))),
            json!(format!("src_{}", &webhook_id(4000)[3..])),
            json!(""),
            json!(null),
            json!(4000),
            // Not older than where the batch started, so it would resend the same webhooks forever.
            json!(pinned),
            json!(webhook_id(4999 + 100)),
        ] {
            let server = cursor_server(next_before.clone());
            let (mut out, printed, _) = captured(false, Some(true));

            let error = run(
                &api(&server),
                Command::Resend(resend_args(Some(Status::Failed), false)),
                &mut out,
            )
            .unwrap_err();

            assert_eq!(
                error,
                format!(
                    "{} didn't give an older webhook ID for the next batch to start from, so the resend stopped. Check the address, or update the server: https://unmissed.dev/docs/upgrade\n\
                     Resent 1,000 webhooks before it stopped. Running this command again would resend those too.",
                    server.url
                ),
                "{next_before}"
            );
            assert_eq!(text(&printed), "2,204 webhooks match.\n", "{next_before}");
            // The count, then one batch, and nothing sent from the bad start.
            let requests = server.requests_to("/api/v1/resends");
            assert_eq!(requests.len(), 2, "{next_before}");
            assert!(requests.iter().all(|request| request.query["before"] == pinned));
        }
    }

    #[test]
    fn a_bulk_resend_stopped_by_a_bad_start_says_so_in_json() {
        let server = cursor_server(json!("\u{1b}[2J"));
        let (mut out, printed, _) = captured(true, None);

        let error = run(
            &api(&server),
            Command::Resend(resend_args(Some(Status::Failed), true)),
            &mut out,
        )
        .unwrap_err();

        assert!(!error.contains('\u{1b}'), "{error}");
        let summary: Value = serde_json::from_str(&text(&printed)).unwrap();
        assert_eq!(summary["matched"], 2204);
        assert_eq!(summary["resent"], 1000);
        assert_eq!(summary["batches"].as_array().unwrap().len(), 1);
        assert_eq!(summary["error"], error.lines().next().unwrap());
        assert!(summary.get("next_before").is_none());
        assert!(summary.get("continue").is_none());
    }

    #[test]
    fn a_bulk_resend_that_breaks_before_any_batch_goes_just_says_why() {
        let server = bulk_server_failing_after(2204, 0);
        let (mut out, printed, _) = captured(false, Some(true));

        let error = run(
            &api(&server),
            Command::Resend(resend_args(Some(Status::Failed), false)),
            &mut out,
        )
        .unwrap_err();

        assert_eq!(text(&printed), "2,204 webhooks match.\n");
        assert_eq!(
            error,
            format!("{} had a problem (500). Try again in a moment.", server.url)
        );
    }

    #[test]
    fn a_span_in_the_resume_command_becomes_the_time_it_meant() {
        let now: Timestamp = "2026-12-08T12:00:00Z".parse().unwrap();
        assert_eq!(absolute("1h", now), "2026-12-08T11:00:00Z");
        assert_eq!(absolute("30m", now), "2026-12-08T11:30:00Z");
        assert_eq!(absolute("7d", now), "2026-12-01T12:00:00Z");
        assert_eq!(absolute("2026-12-05T09:00:00Z", now), "2026-12-05T09:00:00Z");
        assert_eq!(absolute("yesterday", now), "yesterday");
        assert_eq!(absolute("1h ", now), "2026-12-08T11:00:00Z");
        assert_eq!(absolute("3650d", now), "2016-12-10T12:00:00Z");
        // Spans the server turns away stay as they are, so it still does.
        for rejected in ["0h", "3651d", "90s", "+1h", "-1h", "h"] {
            assert_eq!(absolute(rejected, now), rejected);
        }
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn a_bulk_resend_wont_pin_to_anything_but_a_webhook_id() {
        for newest in [
            format!("src_{}", &webhook_id(4999)[3..]),
            format!("\u{1b}x_{}", &webhook_id(4999)[3..]),
        ] {
            let server = TestServer::start(move |_| {
                Reply::json(200, json!({"webhooks": [{"id": newest}], "next_before": null}))
            });
            let (mut out, _, _) = captured(false, Some(true));

            let error = run(
                &api(&server),
                Command::Resend(resend_args(Some(Status::Failed), false)),
                &mut out,
            )
            .unwrap_err();

            assert_eq!(
                error,
                format!(
                    "{} didn't answer like an Unmissed server. Check the address.",
                    server.url
                )
            );
            assert!(server.requests_to("/api/v1/resends").is_empty());
        }
    }

    #[test]
    fn with_no_webhooks_yet_a_bulk_resend_pins_before_them_all() {
        let server = TestServer::start(|request| match request.path.as_str() {
            "/api/v1/webhooks" => Reply::json(200, json!({"webhooks": [], "next_before": null})),
            _ => Reply::json(
                200,
                json!({"dry_run": true, "matched": 0, "resent": 0, "capped": false, "limit": 1000, "next_before": null, "message": ""}),
            ),
        });
        let (mut out, printed, _) = captured(false, None);

        run(
            &api(&server),
            Command::Resend(resend_args(Some(Status::Failed), true)),
            &mut out,
        )
        .unwrap();

        assert_eq!(text(&printed), "No webhooks match, so there's nothing to resend.\n");
        assert_eq!(
            server.requests_to("/api/v1/resends")[0].query["before"],
            "wh_00000000000000000000000000"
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
            error.starts_with("Pass a webhook ID to resend one, or --status to resend many"),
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

    #[test]
    fn a_count_at_the_servers_cap_says_more_than() {
        let server = bulk_server(100_000);
        let (mut out, printed, _) = captured(false, Some(true));
        let mut args = resend_args(Some(Status::Failed), false);
        args.dry_run = true;
        run(&api(&server), Command::Resend(args), &mut out).unwrap();
        assert_eq!(
            text(&printed),
            "More than 100,000 webhooks match. Nothing was resent.\n"
        );

        let (mut out, printed, asked) = captured(false, Some(false));
        run(
            &api(&server),
            Command::Resend(resend_args(Some(Status::Failed), false)),
            &mut out,
        )
        .unwrap();
        assert_eq!(*asked.borrow(), ["Resend more than 100,000 webhooks?"]);
        assert_eq!(
            text(&printed),
            "More than 100,000 webhooks match.\nNothing was resent.\n"
        );

        let server = bulk_server(99_999);
        let (mut out, printed, _) = captured(false, Some(true));
        let mut args = resend_args(Some(Status::Failed), false);
        args.dry_run = true;
        run(&api(&server), Command::Resend(args), &mut out).unwrap();
        assert_eq!(text(&printed), "99,999 webhooks match. Nothing was resent.\n");
    }
}
