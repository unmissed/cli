//! `unmissed destinations`: your apps that webhooks are sent to.

use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};

use crate::api::{Api, Call};
use crate::ids;
use crate::output::{Output, clean, or_dash, table};

#[derive(Subcommand)]
pub enum Command {
    /// List your destinations.
    List,
    /// Show a destination and the sources sending to it.
    Show {
        /// The destination's ID, like dst_….
        destination: String,
    },
    /// Add a destination. Then connect sources to it with `unmissed sources connect`.
    Create(CreateArgs),
    /// Change a destination's URL or rate limit, for every source sending there.
    #[command(visible_alias = "change")]
    Update(UpdateArgs),
    /// Delete a destination no source sends to, with its delivery history.
    Delete {
        /// The destination's ID, like dst_….
        destination: String,
        /// Delete without asking first.
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Args)]
pub struct CreateArgs {
    /// Your app's webhook URL, like https://app.example.com/webhooks.
    url: String,
    /// The most webhooks to send per --rate-limit-per, from every source together.
    #[arg(long)]
    rate_limit: Option<u32>,
    /// second or minute. second when left out.
    #[arg(long)]
    rate_limit_per: Option<String>,
}

#[derive(Args)]
pub struct UpdateArgs {
    /// The destination's ID, like dst_….
    destination: String,
    /// A new URL. Webhooks held while it was down go there right away.
    #[arg(long)]
    url: Option<String>,
    /// The most webhooks to send per --rate-limit-per, or `none` for no limit.
    #[arg(long)]
    rate_limit: Option<String>,
    /// second or minute.
    #[arg(long)]
    rate_limit_per: Option<String>,
}

pub fn run(api: &Api, command: Command, out: &mut Output) -> Result<(), String> {
    match command {
        Command::List => list(api, out),
        Command::Show { destination } => show(api, &destination, out),
        Command::Create(args) => create(api, args, out),
        Command::Update(args) => update(api, args, out),
        Command::Delete { destination, yes } => delete(api, &destination, yes, out),
    }
}

fn list(api: &Api, out: &mut Output) -> Result<(), String> {
    let destinations = api.send(&Call::get("/api/v1/destinations"))?;
    if out.json {
        out.print_json(&destinations);
        return Ok(());
    }

    let destinations = destinations.as_array().cloned().unwrap_or_default();
    if destinations.is_empty() {
        out.line("No destinations yet. Add one with `unmissed destinations create <url>`.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = destinations
        .iter()
        .map(|destination| {
            vec![
                or_dash(&destination["id"]),
                or_dash(&destination["url"]),
                rate(destination),
                sources(destination),
                state(destination, out),
            ]
        })
        .collect();
    out.line(table(&["ID", "URL", "RATE LIMIT", "SOURCES", "STATE"], &rows));

    Ok(())
}

fn rate(destination: &Value) -> String {
    match destination["rate_limit"].as_u64() {
        Some(limit) => format!("{limit}/{}", destination["rate_limit_per"].as_str().unwrap_or("second")),
        None => "none".to_owned(),
    }
}

fn sources(destination: &Value) -> String {
    let names: Vec<String> = destination["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|source| or_dash(&source["name"]))
        .collect();

    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    }
}

fn state(destination: &Value, out: &Output) -> String {
    match destination["down_since"].as_str() {
        Some(since) => format!("down since {}, webhooks held", out.time(since)),
        None => "up".to_owned(),
    }
}

fn show(api: &Api, id: &str, out: &mut Output) -> Result<(), String> {
    ids::check(id, ids::DESTINATION)?;
    let destination = api.send(&Call::get(format!("/api/v1/destinations/{id}")).about(format!("destination {id}")))?;
    if out.json {
        out.print_json(&destination);
        return Ok(());
    }

    out.line(format!("Destination {id}"));
    out.line(format!("URL             {}", or_dash(&destination["url"])));
    out.line(format!("Rate limit      {}", rate(&destination)));
    out.line(format!("State           {}", state(&destination, out)));
    out.line(format!(
        "Last delivered  {}",
        destination["last_delivered_at"]
            .as_str()
            .map_or("never".to_owned(), |at| out.time(at))
    ));

    let sources = destination["sources"].as_array().cloned().unwrap_or_default();
    if sources.is_empty() {
        out.line(format!(
            "Sources         none yet. Connect one with `unmissed sources connect <source> {id}`."
        ));
    } else {
        out.line("Sources");
        for source in &sources {
            let filter = match source["filter_values"].as_str() {
                None => "every webhook".to_owned(),
                Some(values) => format!(
                    "webhooks whose {} {} is {}",
                    source["filter_on"].as_str().unwrap_or("body"),
                    or_dash(&source["filter_field"]),
                    clean(values)
                ),
            };
            out.line(format!(
                "  {} ({})  {filter}",
                or_dash(&source["name"]),
                or_dash(&source["id"])
            ));
        }
    }

    Ok(())
}

fn create(api: &Api, args: CreateArgs, out: &mut Output) -> Result<(), String> {
    let mut body = Map::new();
    body.insert("url".into(), json!(args.url));
    if let Some(limit) = args.rate_limit {
        body.insert("rate_limit".into(), json!(limit));
    }
    if let Some(per) = args.rate_limit_per {
        body.insert("rate_limit_per".into(), json!(per));
    }

    let destination = api.send(
        &Call::post("/api/v1/destinations")
            .json(Value::Object(body))
            .arguments(&["url"]),
    )?;
    if out.json {
        out.print_json(&destination);
        return Ok(());
    }

    out.line(format!(
        "Created destination {} ({}). Send a source's webhooks there with `unmissed sources connect <source> {}`.",
        or_dash(&destination["id"]),
        or_dash(&destination["url"]),
        or_dash(&destination["id"])
    ));

    Ok(())
}

fn update(api: &Api, args: UpdateArgs, out: &mut Output) -> Result<(), String> {
    let id = args.destination;
    ids::check(&id, ids::DESTINATION)?;
    let mut body = Map::new();
    if let Some(url) = args.url {
        body.insert("url".into(), json!(url));
    }
    if let Some(limit) = args.rate_limit {
        let limit = match limit.parse::<u32>() {
            Ok(limit) => json!(limit),
            Err(_) if limit.eq_ignore_ascii_case("none") => Value::Null,
            Err(_) => return Err("Use a number for --rate-limit, like 10, or none.".to_owned()),
        };
        body.insert("rate_limit".into(), limit);
    }
    if let Some(per) = args.rate_limit_per {
        body.insert("rate_limit_per".into(), json!(per));
    }
    if body.is_empty() {
        return Err("Nothing to change. Pass --url, --rate-limit or --rate-limit-per.".to_owned());
    }

    let destination = api.send(
        &Call::patch(format!("/api/v1/destinations/{id}"))
            .json(Value::Object(body))
            .about(format!("destination {id}")),
    )?;
    if out.json {
        out.print_json(&destination);
    } else {
        out.line(format!("Saved destination {id}."));
    }

    Ok(())
}

fn delete(api: &Api, id: &str, yes: bool, out: &mut Output) -> Result<(), String> {
    ids::check(id, ids::DESTINATION)?;
    if !out.confirm(
        &format!("Delete destination {id} and its delivery history? This can't be undone."),
        yes,
    )? {
        out.line("Nothing was deleted.");
        return Ok(());
    }

    let deleted = api.send(&Call::delete(format!("/api/v1/destinations/{id}")).about(format!("destination {id}")))?;
    if out.json {
        out.print_json(&deleted);
    } else {
        out.line(or_dash(&deleted["message"]));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Auth;
    use crate::output::testing::{captured, text};
    use crate::test_server::{Reply, TestServer};

    const BILLING: &str = "dst_01m8qtdxn8fej9xaw69mkc37sz";

    fn api(server: &TestServer) -> Api {
        Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        }
    }

    #[test]
    fn lists_destinations() {
        let server = TestServer::start(|_| {
            Reply::json(
                200,
                json!([{
                    "id": BILLING, "url": "https://app.example.com/…", "rate_limit": 10, "rate_limit_per": "second",
                    "down_since": "2026-12-05T12:00:00Z", "last_delivered_at": null,
                    "sources": [{"id": "src_01m8qtdwp0f6z8p94yf18m8tf0", "name": "Stripe", "filter_on": null, "filter_field": null, "filter_values": null}],
                    "created_at": "2026-12-05T12:00:00Z", "updated_at": "2026-12-05T12:00:00Z"
                }]),
            )
        });
        let (mut out, printed, _) = captured(false, None);

        run(&api(&server), Command::List, &mut out).unwrap();

        assert_eq!(
            text(&printed),
            format!(
                "ID                              URL                        RATE LIMIT  SOURCES  STATE\n\
                 {BILLING}  https://app.example.com/…  10/second   Stripe   down since 2026-12-05 12:00:00, webhooks held\n"
            )
        );
    }

    #[test]
    fn a_destination_a_source_still_sends_to_isnt_deleted() {
        let server = TestServer::start(|_| {
            Reply::json(
                409,
                json!({"message": "A source still sends here. Disconnect every source first, then delete it."}),
            )
        });
        let (mut out, _, _) = captured(false, None);

        let error = run(
            &api(&server),
            Command::Delete {
                destination: BILLING.into(),
                yes: true,
            },
            &mut out,
        )
        .unwrap_err();

        assert_eq!(
            error,
            "A source still sends here. Disconnect every source first, then delete it."
        );
    }

    #[test]
    fn removing_a_rate_limit_sends_null() {
        let server = TestServer::start(|_| Reply::json(200, json!({"id": BILLING})));
        let (mut out, printed, _) = captured(false, None);

        run(
            &api(&server),
            Command::Update(UpdateArgs {
                destination: BILLING.into(),
                url: None,
                rate_limit: Some("none".into()),
                rate_limit_per: None,
            }),
            &mut out,
        )
        .unwrap();

        let sent: Value =
            serde_json::from_str(&server.requests_to(&format!("/api/v1/destinations/{BILLING}"))[0].body).unwrap();
        assert_eq!(sent, json!({"rate_limit": null}));
        assert_eq!(text(&printed), format!("Saved destination {BILLING}.\n"));
    }

    #[test]
    fn a_source_id_isnt_taken_for_a_destination() {
        let server = TestServer::start(|_| Reply::json(200, json!({})));
        let (mut out, _, asked) = captured(false, Some(true));

        let error = run(
            &api(&server),
            Command::Delete {
                destination: "src_01m8qtdwp0f6z8p94yf18m8tf0".into(),
                yes: false,
            },
            &mut out,
        )
        .unwrap_err();

        assert_eq!(error, "That's a source ID. Pass a destination ID, like dst_…");
        assert!(asked.borrow().is_empty());
        assert!(server.requests.lock().unwrap().is_empty());
    }
}
