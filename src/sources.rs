//! `unmissed sources`: the services that send webhooks, and where each sends them.

use std::io::{BufRead, IsTerminal};

use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};

use crate::api::{Api, Call};
use crate::output::{Output, clean, or_dash, table};
use crate::{ids, listen};

#[derive(Subcommand)]
pub enum Command {
    /// List your sources.
    List,
    /// Show a source's settings and where it sends webhooks.
    Show {
        /// The source's name or ID.
        source: String,
    },
    /// Add a source and get the receiving URL to give its sender.
    Create(CreateArgs),
    /// Change a source's settings.
    #[command(visible_alias = "change")]
    Update(UpdateArgs),
    /// Delete a source and every webhook it received.
    Delete {
        /// The source's name or ID.
        source: String,
        /// Delete without asking first.
        #[arg(long, short)]
        yes: bool,
    },
    /// Send a source's webhooks to a destination too.
    Connect(ConnectArgs),
    /// Change which of a source's webhooks go to a destination.
    Filter(FilterArgs),
    /// Stop a source's webhooks going to a destination.
    Disconnect {
        /// The source's name or ID.
        source: String,
        /// The destination's ID, like dst_….
        destination: String,
    },
}

#[derive(Args)]
pub struct CreateArgs {
    /// Who sends these webhooks, like Stripe.
    name: String,
    /// Also send its webhooks to your app at this URL.
    #[arg(long)]
    forward_url: Option<String>,
    #[command(flatten)]
    settings: Settings,
}

#[derive(Args)]
pub struct UpdateArgs {
    /// The source's name or ID.
    source: String,
    /// A new name.
    #[arg(long)]
    name: Option<String>,
    #[command(flatten)]
    settings: Settings,
}

/// Settings shared by create and update. On update, `none`, `off` or `forever` clears one.
#[derive(Args)]
#[cfg_attr(test, derive(Default))]
pub struct Settings {
    /// Who signs the webhooks, like stripe, github, shopify, standard_webhooks or hmac. `none` turns the check off.
    #[arg(long)]
    signature_scheme: Option<String>,
    /// The sender's signing secret. Pass - to read it from stdin, so it stays out of your shell history. `none` removes it.
    #[arg(long)]
    signing_secret: Option<String>,
    /// The header the signature comes in, for hmac and supabase.
    #[arg(long)]
    signature_header: Option<String>,
    /// Drop copies by `content` or by event `id`. `off` keeps them.
    #[arg(long)]
    dedupe_by: Option<String>,
    /// Where the event id is: body or header.
    #[arg(long)]
    dedupe_on: Option<String>,
    /// The body field or header holding the event id, like id.
    #[arg(long)]
    dedupe_field: Option<String>,
    /// How many days to keep webhooks, or `forever`.
    #[arg(long)]
    retention_days: Option<String>,
}

#[derive(Args)]
pub struct ConnectArgs {
    /// The source's name or ID.
    source: String,
    /// The destination's ID, like dst_….
    destination: String,
    #[command(flatten)]
    filter: Filter,
}

#[derive(Args)]
pub struct FilterArgs {
    /// The source's name or ID.
    source: String,
    /// The destination's ID, like dst_….
    destination: String,
    #[command(flatten)]
    filter: Filter,
    /// Send every webhook, removing the filter.
    #[arg(long, conflicts_with = "filter_values")]
    every: bool,
}

#[derive(Args)]
pub struct Filter {
    /// Where the field is: body or header.
    #[arg(long)]
    filter_on: Option<String>,
    /// The body field or header to match, like type.
    #[arg(long)]
    filter_field: Option<String>,
    /// Values that go there, separated by commas, like "invoice.*, customer.created". A leading ! leaves one out.
    #[arg(long)]
    filter_values: Option<String>,
}

pub fn run(api: &Api, command: Command, out: &mut Output) -> Result<(), String> {
    match command {
        Command::List => list(api, out),
        Command::Show { source } => show(api, &source, out),
        Command::Create(args) => create(api, args, out),
        Command::Update(args) => update(api, args, out),
        Command::Delete { source, yes } => delete(api, &source, yes, out),
        Command::Connect(args) => connect(api, args, out),
        Command::Filter(args) => filter(api, args, out),
        Command::Disconnect { source, destination } => disconnect(api, &source, &destination, out),
    }
}

/// The source's ID and what to call it, from its name or ID.
fn find(api: &Api, wanted: &str) -> Result<(String, String), String> {
    if ids::is_any(wanted) {
        ids::check(wanted, ids::SOURCE)?;
        return Ok((wanted.to_owned(), format!("source {wanted}")));
    }
    let source = listen::pick(&listen::sources(api)?, Some(wanted))?;

    Ok((source.id, clean(&source.name)))
}

fn list(api: &Api, out: &mut Output) -> Result<(), String> {
    let sources = api.send(&Call::get("/api/v1/sources"))?;
    if out.json {
        out.print_json(&sources);
        return Ok(());
    }

    let sources = sources.as_array().cloned().unwrap_or_default();
    if sources.is_empty() {
        out.line("No sources yet. Add one with `unmissed sources create <name>`.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = sources
        .iter()
        .map(|source| {
            vec![
                or_dash(&source["id"]),
                or_dash(&source["name"]),
                sends_to(&source["destinations"]),
                or_dash(&source["receiving_url"]),
            ]
        })
        .collect();
    out.line(table(&["ID", "NAME", "SENDS TO", "RECEIVING URL"], &rows));

    Ok(())
}

fn sends_to(destinations: &Value) -> String {
    let ids: Vec<String> = destinations
        .as_array()
        .into_iter()
        .flatten()
        .map(|destination| or_dash(&destination["id"]))
        .collect();

    if ids.is_empty() {
        "nowhere, held".to_owned()
    } else {
        ids.join(", ")
    }
}

fn show(api: &Api, wanted: &str, out: &mut Output) -> Result<(), String> {
    let (id, name) = find(api, wanted)?;
    let source = api.send(&Call::get(format!("/api/v1/sources/{id}")).about(name))?;
    if out.json {
        out.print_json(&source);
    } else {
        describe(&source, out);
    }

    Ok(())
}

fn describe(source: &Value, out: &mut Output) {
    out.line(format!("{} ({})", or_dash(&source["name"]), or_dash(&source["id"])));
    out.line(format!(
        "Receiving URL  {}",
        source["receiving_url"]
            .as_str()
            .map_or("hidden from viewers".to_owned(), clean)
    ));

    let signatures = match source["signature_scheme"].as_str() {
        None => "not checked".to_owned(),
        Some(scheme) if source["signing_secret_unreadable"] == true => format!(
            "{} check, but the secret can't be read with this server's key, so every webhook fails. Set it again with --signing-secret.",
            clean(scheme)
        ),
        Some(scheme) if source["signatures_unchecked"] == true => format!(
            "{} check waiting for a secret, so webhooks get through unchecked. Set one with --signing-secret.",
            clean(scheme)
        ),
        Some(scheme) => format!("{} check, secret set", clean(scheme)),
    };
    out.line(format!("Signatures     {signatures}"));

    let duplicates = match (source["dedupe_by"].as_str(), source["dedupe_on"].as_str()) {
        (Some("content"), _) => "dropped when the body is the same".to_owned(),
        (Some("id"), on) => format!(
            "dropped when the {} {} is the same",
            on.unwrap_or("body"),
            or_dash(&source["dedupe_field"])
        ),
        _ => "kept".to_owned(),
    };
    out.line(format!("Duplicates     {duplicates}"));
    out.line(format!(
        "Kept for       {}",
        source["retention_days"]
            .as_u64()
            .map_or("forever".to_owned(), |days| crate::output::count(days, "day"))
    ));

    let destinations = source["destinations"].as_array().cloned().unwrap_or_default();
    if destinations.is_empty() {
        out.line(format!(
            "Sends to       nowhere yet, so its webhooks are held. Connect a destination with `unmissed sources connect {} <destination>`.",
            or_dash(&source["id"])
        ));
        return;
    }
    out.line("Sends to");
    for destination in &destinations {
        out.line(format!(
            "  {} {}  {}",
            or_dash(&destination["id"]),
            or_dash(&destination["url"]),
            filter_words(destination)
        ));
    }
}

/// "every webhook", or which ones a filter lets through.
fn filter_words(connection: &Value) -> String {
    match connection["filter_values"].as_str() {
        None => "every webhook".to_owned(),
        Some(values) => format!(
            "webhooks whose {} {} is {}",
            connection["filter_on"].as_str().unwrap_or("body"),
            or_dash(&connection["filter_field"]),
            clean(values)
        ),
    }
}

fn create(api: &Api, args: CreateArgs, out: &mut Output) -> Result<(), String> {
    let mut body = args.settings.body(false)?;
    body.insert("name".into(), json!(args.name));
    if let Some(url) = args.forward_url {
        body.insert("forward_url".into(), json!(url));
    }

    let source = api.send(
        &Call::post("/api/v1/sources")
            .json(Value::Object(body))
            .arguments(&["name"]),
    )?;
    if out.json {
        out.print_json(&source);
        return Ok(());
    }

    out.line(format!(
        "Created {}. Give its sender this receiving URL in place of your app's URL:",
        or_dash(&source["name"])
    ));
    out.line(format!("  {}", or_dash(&source["receiving_url"])));
    match source["destinations"]
        .as_array()
        .and_then(|destinations| destinations.first())
    {
        Some(destination) => out.line(format!(
            "Its webhooks go to destination {} ({}).",
            or_dash(&destination["id"]),
            or_dash(&destination["url"])
        )),
        None => out.line(format!(
            "Its webhooks are held until you connect a destination: unmissed sources connect {} <destination>",
            or_dash(&source["id"])
        )),
    }

    Ok(())
}

fn update(api: &Api, args: UpdateArgs, out: &mut Output) -> Result<(), String> {
    let mut body = args.settings.body(true)?;
    if let Some(name) = args.name {
        body.insert("name".into(), json!(name));
    }
    if body.is_empty() {
        return Err(
            "Nothing to change. Pass a setting, like --name or --retention-days. See `unmissed sources update --help`."
                .to_owned(),
        );
    }

    let (id, name) = find(api, &args.source)?;
    let source = api.send(
        &Call::patch(format!("/api/v1/sources/{id}"))
            .json(Value::Object(body))
            .about(name),
    )?;
    if out.json {
        out.print_json(&source);
        return Ok(());
    }

    out.line(format!("Saved {}.", or_dash(&source["name"])));
    if source["signatures_unchecked"] == true {
        out.line("Its webhooks get through unchecked until you set --signing-secret.");
    }

    Ok(())
}

impl Settings {
    /// The settings given, as the API takes them. On update, a clearing word sends `null`.
    fn body(self, update: bool) -> Result<Map<String, Value>, String> {
        let mut body = Map::new();
        let clearable = |value: String, clear: &str| {
            if update && value.eq_ignore_ascii_case(clear) {
                Value::Null
            } else {
                json!(value)
            }
        };

        if let Some(scheme) = self.signature_scheme {
            body.insert("signature_scheme".into(), clearable(scheme, "none"));
        }
        if let Some(secret) = self.signing_secret {
            let secret = if secret == "-" { read_secret()? } else { secret };
            body.insert("signing_secret".into(), clearable(secret, "none"));
        }
        if let Some(header) = self.signature_header {
            body.insert("signature_header".into(), clearable(header, "none"));
        }
        if let Some(by) = self.dedupe_by {
            body.insert("dedupe_by".into(), clearable(by, "off"));
        }
        if let Some(on) = self.dedupe_on {
            body.insert("dedupe_on".into(), clearable(on, "none"));
        }
        if let Some(field) = self.dedupe_field {
            body.insert("dedupe_field".into(), clearable(field, "none"));
        }
        if let Some(days) = self.retention_days {
            let days = match days.parse::<u32>() {
                Ok(days) => json!(days),
                Err(_) if days.eq_ignore_ascii_case("forever") => Value::Null,
                Err(_) => return Err("Use a number of days for --retention-days, like 30, or forever.".to_owned()),
            };
            body.insert("retention_days".into(), days);
        }

        Ok(body)
    }
}

fn read_secret() -> Result<String, String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprintln!("Paste the signing secret, then press Enter:");
    }
    let mut secret = String::new();
    stdin
        .lock()
        .read_line(&mut secret)
        .map_err(|error| format!("Couldn't read the signing secret: {error}"))?;
    let secret = secret.trim_end_matches(['\r', '\n']).to_owned();
    if secret.is_empty() {
        return Err("No signing secret came in on stdin.".to_owned());
    }

    Ok(secret)
}

fn delete(api: &Api, wanted: &str, yes: bool, out: &mut Output) -> Result<(), String> {
    let (id, name) = find(api, wanted)?;
    if !out.confirm(
        &format!("Delete {name} and every webhook it received? This can't be undone."),
        yes,
    )? {
        out.line("Nothing was deleted.");
        return Ok(());
    }

    let deleted = api.send(&Call::delete(format!("/api/v1/sources/{id}")).about(name))?;
    if out.json {
        out.print_json(&deleted);
    } else {
        out.line(or_dash(&deleted["message"]));
    }

    Ok(())
}

impl Filter {
    fn body(self) -> Map<String, Value> {
        let mut body = Map::new();
        if let Some(on) = self.filter_on {
            body.insert("filter_on".into(), json!(on));
        }
        if let Some(field) = self.filter_field {
            body.insert("filter_field".into(), json!(field));
        }
        if let Some(values) = self.filter_values {
            body.insert("filter_values".into(), json!(values));
        }
        body
    }
}

fn connect(api: &Api, args: ConnectArgs, out: &mut Output) -> Result<(), String> {
    ids::check(&args.destination, ids::DESTINATION)?;
    let (id, name) = find(api, &args.source)?;
    let mut body = args.filter.body();
    body.insert("destination_id".into(), json!(args.destination));

    let connection = api.send(
        &Call::post(format!("/api/v1/sources/{id}/destinations"))
            .json(Value::Object(body))
            .about(format!("{name} or destination {}", args.destination))
            .arguments(&["destination_id"]),
    )?;
    if out.json {
        out.print_json(&connection);
    } else {
        out.line(format!(
            "{name} now sends {} to destination {}.",
            filter_words(&connection),
            args.destination
        ));
    }

    Ok(())
}

fn filter(api: &Api, args: FilterArgs, out: &mut Output) -> Result<(), String> {
    ids::check(&args.destination, ids::DESTINATION)?;
    let mut body = args.filter.body();
    if args.every {
        body.insert("filter_values".into(), Value::Null);
    }
    if body.is_empty() {
        return Err("Nothing to change. Pass --filter-values, or --every to send every webhook.".to_owned());
    }

    let (id, name) = find(api, &args.source)?;
    let connection = api.send(
        &Call::patch(format!("/api/v1/sources/{id}/destinations/{}", args.destination))
            .json(Value::Object(body))
            .about(format!("connection from {name} to destination {}", args.destination)),
    )?;
    if out.json {
        out.print_json(&connection);
    } else {
        out.line(format!(
            "{name} now sends {} to destination {}.",
            filter_words(&connection),
            args.destination
        ));
    }

    Ok(())
}

fn disconnect(api: &Api, wanted: &str, destination: &str, out: &mut Output) -> Result<(), String> {
    ids::check(destination, ids::DESTINATION)?;
    let (id, name) = find(api, wanted)?;
    let disconnected = api.send(
        &Call::delete(format!("/api/v1/sources/{id}/destinations/{destination}"))
            .about(format!("connection from {name} to destination {destination}")),
    )?;
    if out.json {
        out.print_json(&disconnected);
    } else {
        out.line(or_dash(&disconnected["message"]));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Auth;
    use crate::output::testing::{captured, text};
    use crate::test_server::{Reply, TestServer};

    const STRIPE: &str = "src_01m8qtdwp0f6z8p94yf18m8tf0";
    const BILLING: &str = "dst_01m8qtdxn8fej9xaw69mkc37sz";
    const ORDERS: &str = "dst_01m8qtdyk4g2bm7v1p0xq9e3hn";

    fn api(server: &TestServer) -> Api {
        Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        }
    }

    fn stripe() -> Value {
        json!({
            "id": STRIPE, "name": "Stripe", "receiving_url": "https://hooks.example.com/in/abc",
            "signature_scheme": "stripe", "has_signing_secret": false, "signing_secret_unreadable": false,
            "signatures_unchecked": true, "signature_header": null, "dedupe_by": "id", "dedupe_on": "body",
            "dedupe_field": "id", "retention_days": 30,
            "destinations": [{"id": BILLING, "url": "https://app.example.com/…", "filter_on": "body", "filter_field": "type", "filter_values": "invoice.*"}],
            "created_at": "2026-12-05T12:00:00Z", "updated_at": "2026-12-05T12:00:00Z"
        })
    }

    fn server() -> TestServer {
        let one = format!("/api/v1/sources/{STRIPE}");
        let destinations = format!("/api/v1/sources/{STRIPE}/destinations");
        TestServer::start(move |request| match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/v1/sources") => Reply::json(200, json!([stripe()])),
            ("GET" | "PATCH", path) if path == one => Reply::json(200, stripe()),
            ("POST", "/api/v1/sources") => Reply::json(
                422,
                json!({"message": "You already have a source with that name.", "errors": {"name": ["You already have a source with that name."]}}),
            ),
            ("DELETE", path) if path == one => Reply::json(
                200,
                json!({"deleted": {"source": {"id": STRIPE, "name": "Stripe"}, "webhooks": 12, "disconnected_destination_ids": [BILLING]}, "message": "Deleted Stripe and its 12 webhooks. Its destination stays."}),
            ),
            ("POST", path) if path == destinations => Reply::json(
                201,
                json!({"source_id": STRIPE, "destination_id": ORDERS, "filter_on": null, "filter_field": null, "filter_values": null}),
            ),
            _ => Reply::json(404, json!({"message": "Not Found"})),
        })
    }

    #[test]
    fn shows_a_source_found_by_name() {
        let server = server();
        let (mut out, printed, _) = captured(false, None);

        run(
            &api(&server),
            Command::Show {
                source: "stripe".into(),
            },
            &mut out,
        )
        .unwrap();

        assert_eq!(
            text(&printed),
            format!(
                "Stripe ({STRIPE})\n\
                 Receiving URL  https://hooks.example.com/in/abc\n\
                 Signatures     stripe check waiting for a secret, so webhooks get through unchecked. Set one with --signing-secret.\n\
                 Duplicates     dropped when the body id is the same\n\
                 Kept for       30 days\n\
                 Sends to\n\
                 \x20 {BILLING} https://app.example.com/…  webhooks whose body type is invoice.*\n"
            )
        );
    }

    #[test]
    fn lists_sources() {
        let server = server();
        let (mut out, printed, _) = captured(false, None);

        run(&api(&server), Command::List, &mut out).unwrap();

        assert_eq!(
            text(&printed),
            format!(
                "ID                              NAME    SENDS TO                        RECEIVING URL\n\
                 {STRIPE}  Stripe  {BILLING}  https://hooks.example.com/in/abc\n"
            )
        );
    }

    #[test]
    fn a_name_thats_taken_says_so_under_the_argument() {
        let server = server();
        let (mut out, _, _) = captured(false, None);

        let error = run(
            &api(&server),
            Command::Create(CreateArgs {
                name: "Stripe".into(),
                forward_url: None,
                settings: Settings::default(),
            }),
            &mut out,
        )
        .unwrap_err();

        assert_eq!(error, "name: You already have a source with that name.");
    }

    #[test]
    fn updating_sends_only_whats_given_and_clears_with_words() {
        let server = server();
        let (mut out, printed, _) = captured(false, None);

        run(
            &api(&server),
            Command::Update(UpdateArgs {
                source: STRIPE.into(),
                name: None,
                settings: Settings {
                    retention_days: Some("forever".into()),
                    dedupe_by: Some("off".into()),
                    ..Settings::default()
                },
            }),
            &mut out,
        )
        .unwrap();

        let sent: Value =
            serde_json::from_str(&server.requests_to(&format!("/api/v1/sources/{STRIPE}"))[0].body).unwrap();
        assert_eq!(sent, json!({"retention_days": null, "dedupe_by": null}));
        assert_eq!(
            text(&printed),
            "Saved Stripe.\nIts webhooks get through unchecked until you set --signing-secret.\n"
        );
        // Found by id, so there was no need to list the sources.
        assert!(server.requests_to("/api/v1/sources").is_empty());
    }

    #[test]
    fn deleting_asks_first() {
        let server = server();
        let (mut out, printed, asked) = captured(false, Some(false));

        run(
            &api(&server),
            Command::Delete {
                source: "Stripe".into(),
                yes: false,
            },
            &mut out,
        )
        .unwrap();
        assert_eq!(text(&printed), "Nothing was deleted.\n");
        assert_eq!(
            *asked.borrow(),
            ["Delete Stripe and every webhook it received? This can't be undone."]
        );

        let (mut out, printed, _) = captured(false, None);
        run(
            &api(&server),
            Command::Delete {
                source: "Stripe".into(),
                yes: true,
            },
            &mut out,
        )
        .unwrap();
        assert_eq!(
            text(&printed),
            "Deleted Stripe and its 12 webhooks. Its destination stays.\n"
        );
    }

    #[test]
    fn connecting_says_what_goes_where() {
        let server = server();
        let (mut out, printed, _) = captured(false, None);

        run(
            &api(&server),
            Command::Connect(ConnectArgs {
                source: "Stripe".into(),
                destination: ORDERS.into(),
                filter: Filter {
                    filter_on: None,
                    filter_field: None,
                    filter_values: None,
                },
            }),
            &mut out,
        )
        .unwrap();

        assert_eq!(
            text(&printed),
            format!("Stripe now sends every webhook to destination {ORDERS}.\n")
        );
        let sent: Value =
            serde_json::from_str(&server.requests_to(&format!("/api/v1/sources/{STRIPE}/destinations"))[0].body)
                .unwrap();
        assert_eq!(sent, json!({"destination_id": ORDERS}));
    }

    #[test]
    fn an_unknown_source_lists_the_ones_there_are() {
        let server = server();
        let (mut out, _, _) = captured(false, None);

        let error = run(
            &api(&server),
            Command::Show {
                source: "Shopify".into(),
            },
            &mut out,
        )
        .unwrap_err();

        assert_eq!(
            error,
            format!("No source called Shopify. Your sources:\n  {STRIPE}  Stripe")
        );
    }

    #[test]
    fn an_id_of_another_kind_is_caught_before_asking_the_server() {
        let server = server();
        let (mut out, _, _) = captured(false, None);

        let error = run(&api(&server), Command::Show { source: BILLING.into() }, &mut out).unwrap_err();
        assert_eq!(error, "That's a destination ID. Pass a source ID, like src_…");

        let error = run(
            &api(&server),
            Command::Disconnect {
                source: "Stripe".into(),
                destination: STRIPE.into(),
            },
            &mut out,
        )
        .unwrap_err();
        assert_eq!(error, "That's a source ID. Pass a destination ID, like dst_…");

        let error = run(
            &api(&server),
            Command::Connect(ConnectArgs {
                source: "Stripe".into(),
                destination: "5".into(),
                filter: Filter {
                    filter_on: None,
                    filter_field: None,
                    filter_values: None,
                },
            }),
            &mut out,
        )
        .unwrap_err();
        assert_eq!(error, "That isn't a destination ID. Pass one like dst_…");

        assert!(server.requests.lock().unwrap().is_empty());
    }
}
