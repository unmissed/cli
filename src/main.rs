mod api;
mod auth;
mod destinations;
mod http;
mod ids;
mod listen;
mod login;
mod output;
mod sources;
mod sse;
#[cfg(test)]
mod test_server;
mod webhooks;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use crate::api::{Api, Auth, Call, OLDER_SERVER};
use crate::auth::{SignIn, Store};
use crate::output::{Output, or_dash};

/// Unmissed from your terminal: send webhooks to the app on your machine, find and resend them,
/// and set up sources and destinations.
#[derive(Parser)]
#[command(name = "unmissed", version)]
struct Cli {
    /// Your Unmissed server, like https://hooks.example.com. Without it, the one you last signed in to.
    #[arg(long, env = "UNMISSED_URL", global = true, hide_env_values = true)]
    server: Option<String>,
    /// An API token from the CLI page, for scripts and CI. Without it, the CLI uses your `unmissed login` sign-in.
    #[arg(long, env = "UNMISSED_TOKEN", global = true, hide_env_values = true)]
    token: Option<String>,
    /// Print the server's JSON, for scripts and agents.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in to your Unmissed server in the browser.
    Login {
        /// Your Unmissed server, like https://hooks.example.com.
        url: Option<String>,
        /// Print the sign-in link instead of opening the browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Sign out, and disconnect the CLI from your server.
    Logout,
    /// Show the server you're signed in to, as whom, and with what access.
    Whoami,
    /// Send every new webhook a source receives to a URL on your machine.
    Listen {
        /// The source's name or ID. Optional when you only have one.
        source: Option<String>,
        /// Where your app takes webhooks, like http://localhost:3000/webhooks.
        #[arg(long, short)]
        forward: String,
        /// Your Supabase webhook secret, for a Supabase source. Unmissed hides it, so the CLI puts it
        /// back in the header your app checks.
        #[arg(long, env = "UNMISSED_SECRET", hide_env_values = true, allow_hyphen_values = true)]
        secret: Option<String>,
    },
    /// Find webhooks, see how they went, and resend them.
    #[command(subcommand)]
    Webhooks(webhooks::Command),
    /// List and set up sources, the services that send you webhooks.
    Sources {
        #[command(subcommand)]
        command: Option<sources::Command>,
    },
    /// List and set up destinations, your apps that webhooks go to.
    #[command(subcommand)]
    Destinations(destinations::Command),
}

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
    let mut out = Output::terminal(cli.json);
    let server = cli.server.filter(|server| !server.trim().is_empty());
    let token = cli.token.filter(|token| !token.trim().is_empty());

    match cli.command {
        Command::Login { url, no_browser } => login(
            &Store::from_env()?,
            url.or(server),
            no_browser,
            // Only the environment's token outlasts this command. One passed with --token doesn't.
            std::env::var("UNMISSED_TOKEN").is_ok_and(|token| !token.trim().is_empty()),
            &mut out,
        ),
        Command::Logout => logout(&Store::from_env()?, server, token.is_some(), &mut out),
        Command::Whoami => whoami(&connect(server, token, Store::from_env)?, &mut out),
        Command::Listen { .. } if out.json => {
            Err("`unmissed listen` doesn't have JSON output. Run it without --json.".to_owned())
        }
        Command::Listen {
            source,
            forward,
            secret,
        } => listen::run(
            &connect(server, token, Store::from_env)?,
            source.as_deref(),
            &forward,
            secret.as_deref().filter(|secret| !secret.is_empty()),
        ),
        Command::Webhooks(command) => webhooks::run(&connect(server, token, Store::from_env)?, command, &mut out),
        Command::Sources { command } => sources::run(
            &connect(server, token, Store::from_env)?,
            command.unwrap_or(sources::Command::List),
            &mut out,
        ),
        Command::Destinations(command) => {
            destinations::run(&connect(server, token, Store::from_env)?, command, &mut out)
        }
    }
}

/// The server to talk to and how to sign in: an API token when one is set, otherwise the
/// sign-in saved by `unmissed login`. A token never reads the saved sign-ins, so it works
/// wherever a script runs, and never goes to a server it wasn't meant for.
fn connect(
    server: Option<String>,
    token: Option<String>,
    store: impl FnOnce() -> Result<Store, String>,
) -> Result<Api, String> {
    if let Some(token) = token {
        let server = server.ok_or(
            "Say which server this token is for. Set UNMISSED_URL or pass --server, like https://hooks.example.com.",
        )?;
        return Ok(Api {
            server: login::server_url(&server)?,
            auth: Auth::Token(token),
        });
    }

    let store = store()?;
    let credentials = store.load()?;
    let server = match server {
        Some(server) => login::server_url(&server)?,
        None => credentials.default.clone().ok_or(
            "Sign in first with `unmissed login <your server's address>`. For scripts, set UNMISSED_URL and UNMISSED_TOKEN to a token from the CLI page.",
        )?,
    };
    if !credentials.sign_ins.contains_key(&server) {
        return Err(auth::not_signed_in(&server));
    }

    Ok(Api {
        server,
        auth: Auth::SignIn(store),
    })
}

/// Said after `login` when a token is set, since the token wins over the sign-in just made.
const TOKEN_STILL_SET: &str = "UNMISSED_TOKEN is set, so commands go on using that token, not this sign-in. To use this sign-in, run `unset UNMISSED_TOKEN`.";

fn login(
    store: &Store,
    server: Option<String>,
    no_browser: bool,
    token_set: bool,
    out: &mut Output,
) -> Result<(), String> {
    let server = match server {
        Some(server) => login::server_url(&server)?,
        None => store.load()?.default.ok_or(
            "Which server? Run `unmissed login` with your server's address, like `unmissed login https://hooks.example.com`.",
        )?,
    };

    let sign_in = login::login(store, &server, &mut |url| {
        if no_browser || !login::open_browser(url) {
            eprintln!("To sign in to {server}, open this link in your browser:\n\n  {url}\n");
        } else {
            eprintln!("Opening your browser to sign in to {server}. If it doesn't open, go to:\n\n  {url}\n");
        }
        eprintln!("Waiting for you to finish in the browser...");
    })?;

    signed_in(store, &server, &sign_in, token_set, out)
}

/// Says who `login` signed in as, and with what access.
fn signed_in(store: &Store, server: &str, sign_in: &SignIn, token_set: bool, out: &mut Output) -> Result<(), String> {
    let api = Api {
        server: server.to_owned(),
        auth: Auth::SignIn(store.clone()),
    };
    let me = match api.send(&Call::get("/api/v1/me")) {
        Ok(me) => Some(me),
        Err(failure) if failure.message == OLDER_SERVER => return Err(failure.message),
        Err(_) => None,
    };
    if out.json {
        out.print_json(&json!({ "server": server, "scope": sign_in.scope, "me": me }));
        // On stderr, so a script reading the JSON still gets only the JSON.
        if token_set {
            eprintln!("{TOKEN_STILL_SET}");
        }
        return Ok(());
    }

    let who = me
        .as_ref()
        .map(|me| format!(" as {}", or_dash(&me["email"])))
        .unwrap_or_default();
    if sign_in.read_only() && me.as_ref().is_some_and(is_viewer) {
        out.line(format!(
            "Signed in to {server}{who} with read-only access. You're a Viewer, so to change things, ask an admin to make you a member."
        ));
    } else if sign_in.read_only() {
        out.line(format!(
            "Signed in to {server}{who} with read-only access. To change things, run `unmissed login {server}` again and choose full access."
        ));
    } else {
        out.line(format!("Signed in to {server}{who}."));
    }
    if token_set {
        out.line(TOKEN_STILL_SET);
    }

    Ok(())
}

fn logout(store: &Store, server: Option<String>, token_set: bool, out: &mut Output) -> Result<(), String> {
    let server = match server {
        Some(server) => Some(login::server_url(&server)?),
        None => store.load()?.default,
    };
    let Some(server) = server else {
        if out.json {
            out.print_json(&json!({ "server": null, "signed_out": false, "disconnected": false }));
        } else {
            out.line("You're not signed in.");
        }
        return Ok(());
    };

    let signed_out = login::logout(store, &server)?;
    if out.json {
        out.print_json(&json!({
            "server": server,
            "signed_out": signed_out.is_some(),
            "disconnected": signed_out == Some(true),
        }));
        return Ok(());
    }

    let message = match signed_out {
        None => format!("You're not signed in to {server}."),
        Some(true) => format!("Signed out of {server}."),
        Some(false) => format!(
            "Signed out here, but couldn't reach {server} to disconnect the CLI. Disconnect it on your Account page there."
        ),
    };
    out.line(message);
    if token_set {
        out.line("UNMISSED_TOKEN is still set, so commands go on using that token.");
    }

    Ok(())
}

fn whoami(api: &Api, out: &mut Output) -> Result<(), String> {
    let me = api.send(&Call::get("/api/v1/me"))?;
    let signed_in_with = match api.auth {
        Auth::Token(_) => "token",
        Auth::SignIn(_) => "login",
    };
    if out.json {
        let mut me = me;
        if let Value::Object(fields) = &mut me {
            fields.insert("server".into(), json!(api.server));
            fields.insert("signed_in_with".into(), json!(signed_in_with));
        }
        out.print_json(&me);
        return Ok(());
    }

    let server = &api.server;
    out.line(format!("Server  {server}"));
    out.line(format!(
        "Person  {} ({}), {}",
        or_dash(&me["name"]),
        or_dash(&me["email"]),
        or_dash(&me["role"])
    ));
    let how = match signed_in_with {
        "token" => format!("with the API token {}", or_dash(&me["via"]["name"])),
        _ => "signed in with `unmissed login`".to_owned(),
    };
    let access = match me["access"].as_str() {
        Some("read_only") if is_viewer(&me) => {
            format!("Read-only, {how}. To change things, ask an admin to make you a member.")
        }
        Some("read_only") => {
            format!("Read-only, {how}. To change things, run `unmissed login {server}` and choose full access.")
        }
        _ => format!("Full access, {how}."),
    };
    out.line(format!("Access  {access}"));

    Ok(())
}

/// Viewers can only ever sign in read-only, so choosing full access isn't a way forward for them.
fn is_viewer(me: &Value) -> bool {
    me["role"] == "viewer"
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::output::testing::{captured, text};
    use crate::test_server::{Reply, TestServer};

    fn me(access: &'static str, kind: &'static str) -> TestServer {
        me_as("admin", access, kind)
    }

    fn me_as(role: &'static str, access: &'static str, kind: &'static str) -> TestServer {
        TestServer::start(move |_| {
            Reply::json(
                200,
                json!({"name": "Sam", "email": "sam@example.com", "role": role, "access": access, "via": {"kind": kind, "id": "tok_01m8qtdwp0f6z8p94yf18m8tf0", "name": "My laptop"}}),
            )
        })
    }

    #[test]
    fn whoami_shows_the_server_person_and_access() {
        let server = me("full", "api_token");
        let api = Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        };
        let (mut out, printed, _) = captured(false, None);

        whoami(&api, &mut out).unwrap();

        assert_eq!(
            text(&printed),
            format!(
                "Server  {}\nPerson  Sam (sam@example.com), admin\nAccess  Full access, with the API token My laptop.\n",
                server.url
            )
        );
    }

    #[test]
    fn whoami_says_how_to_get_full_access() {
        let server = me("read_only", "oauth_client");
        let (_dir, store) = auth::test_store_with(auth::test_sign_in(&server.url, auth::now() + 3600));
        let api = Api {
            server: server.url.clone(),
            auth: Auth::SignIn(store),
        };
        let (mut out, printed, _) = captured(true, None);

        whoami(&api, &mut out).unwrap();

        let me: Value = serde_json::from_str(&text(&printed)).unwrap();
        assert_eq!(me["access"], "read_only");
        assert_eq!(me["server"], server.url.as_str());
        assert_eq!(me["signed_in_with"], "login");

        let (mut out, printed, _) = captured(false, None);
        whoami(&api, &mut out).unwrap();
        assert!(text(&printed).contains(&format!(
            "Access  Read-only, signed in with `unmissed login`. To change things, run `unmissed login {}` and choose full access.",
            server.url
        )));
    }

    #[test]
    fn whoami_tells_a_viewer_to_ask_an_admin() {
        let server = me_as("viewer", "read_only", "oauth_client");
        let (_dir, store) = auth::test_store_with(auth::test_sign_in(&server.url, auth::now() + 3600));
        let api = Api {
            server: server.url.clone(),
            auth: Auth::SignIn(store),
        };
        let (mut out, printed, _) = captured(false, None);

        whoami(&api, &mut out).unwrap();

        assert!(text(&printed).contains(
            "Access  Read-only, signed in with `unmissed login`. To change things, ask an admin to make you a member."
        ));
    }

    #[test]
    fn a_token_wins_over_a_sign_in_and_a_sign_in_needs_no_token() {
        let (_dir, store) = auth::test_store_with(auth::test_sign_in("https://hooks.example.com", auth::now()));

        let api = connect(None, None, || Ok(store.clone())).unwrap();
        assert_eq!(api.server, "https://hooks.example.com");
        assert!(matches!(api.auth, Auth::SignIn(_)));

        let api = connect(Some("https://hooks.example.com/".into()), Some("unm_x".into()), || {
            panic!("a token read the saved sign-ins")
        })
        .unwrap();
        assert_eq!(api.server, "https://hooks.example.com");
        assert!(matches!(api.auth, Auth::Token(ref token) if token == "unm_x"));

        let error = connect(Some("https://other.example.com".into()), None, || Ok(store.clone()))
            .err()
            .unwrap();
        assert!(
            error.starts_with("You're not signed in to https://other.example.com."),
            "{error}"
        );
    }

    #[test]
    fn a_server_with_an_untrusted_certificate_says_how_to_trust_it() {
        let ca = crate::test_server::PrivateCa::new();
        let server = TestServer::start_tls(&ca, |_| Reply::json(200, json!({})));
        let api = Api {
            server: server.url.clone(),
            auth: Auth::Token("unm_test".into()),
        };
        let (mut out, _, _) = captured(false, None);

        let error = whoami(&api, &mut out).unwrap_err();

        assert!(
            error.starts_with(&format!(
                "This computer doesn't trust the certificate {} uses.",
                server.url
            )),
            "{error}"
        );
    }

    #[test]
    fn with_nothing_set_it_says_how_to_sign_in() {
        let dir = auth::tempdir::Dir::new();
        let store = Store::at(dir.path());

        let error = connect(None, None, || Ok(store.clone())).err().unwrap();
        assert!(error.starts_with("Sign in first with `unmissed login"), "{error}");

        // A token never falls back to whichever server was signed in to last.
        let (_dir, store) = auth::test_store_with(auth::test_sign_in("https://hooks.example.com", auth::now()));
        let error = connect(None, Some("unm_x".into()), || Ok(store.clone())).err().unwrap();
        assert_eq!(
            error,
            "Say which server this token is for. Set UNMISSED_URL or pass --server, like https://hooks.example.com."
        );
    }

    #[test]
    fn logging_in_with_a_token_set_says_the_token_still_wins() {
        let server = me("full", "oauth_client");
        let sign_in = auth::test_sign_in(&server.url, auth::now() + 3600);
        let (_dir, store) = auth::test_store_with(sign_in.clone());

        let (mut out, printed, _) = captured(false, None);
        signed_in(&store, &server.url, &sign_in, true, &mut out).unwrap();
        assert_eq!(
            text(&printed),
            format!(
                "Signed in to {} as sam@example.com.\nUNMISSED_TOKEN is set, so commands go on using that token, not this sign-in. To use this sign-in, run `unset UNMISSED_TOKEN`.\n",
                server.url
            )
        );

        let (mut out, printed, _) = captured(false, None);
        signed_in(&store, &server.url, &sign_in, false, &mut out).unwrap();
        assert_eq!(
            text(&printed),
            format!("Signed in to {} as sam@example.com.\n", server.url)
        );

        // A script reading the JSON gets only the JSON.
        let (mut out, printed, _) = captured(true, None);
        signed_in(&store, &server.url, &sign_in, true, &mut out).unwrap();
        let printed: Value = serde_json::from_str(&text(&printed)).unwrap();
        assert_eq!(printed["me"]["email"], "sam@example.com");
    }

    #[test]
    fn logging_out_with_json_says_what_happened() {
        let dir = auth::tempdir::Dir::new();
        let store = Store::at(dir.path());
        let (mut out, printed, _) = captured(true, None);

        logout(&store, None, true, &mut out).unwrap();

        let printed: Value = serde_json::from_str(&text(&printed)).unwrap();
        assert_eq!(
            printed,
            json!({"server": null, "signed_out": false, "disconnected": false})
        );
    }

    #[test]
    fn the_cli_parses() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
