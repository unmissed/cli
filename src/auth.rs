//! Sign-ins saved by `unmissed login`, and keeping their access tokens fresh.
//!
//! Each refresh token works once, and sending a used one again makes the server disconnect the
//! CLI. So a refresh happens under a lock on the credentials file: copies of the CLI running at
//! the same time take turns, and each one reads the file again once it holds the lock, using the
//! tokens the one before it saved rather than refreshing with the same old one.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::api::Failure;
use crate::http;
use crate::login::same_origin;
use crate::output::clean;

/// The CLI's client ID on every Unmissed server.
pub const CLIENT_ID: &str = "unmissed-cli";
/// Access tokens are renewed this many seconds before they expire.
const EARLY: i64 = 60;

/// One server the CLI signed in to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignIn {
    pub server: String,
    pub token_endpoint: String,
    pub revocation_endpoint: Option<String>,
    pub resource: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: i64,
    /// `read write` for full access, `read` for read-only.
    pub scope: String,
}

impl SignIn {
    pub fn fresh(&self) -> bool {
        self.expires_at - now() > EARLY
    }

    pub fn read_only(&self) -> bool {
        !self.scope.split_whitespace().any(|scope| scope == "write")
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Credentials {
    /// The server used when none is named.
    pub default: Option<String>,
    #[serde(default)]
    pub sign_ins: BTreeMap<String, SignIn>,
}

impl Credentials {
    pub fn forget(&mut self, server: &str) -> Option<SignIn> {
        if self.default.as_deref() == Some(server) {
            self.default = self.sign_ins.keys().find(|other| *other != server).cloned();
        }
        self.sign_ins.remove(server)
    }
}

/// Where sign-ins are kept: a file only its owner can read, in a folder only they can open.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

/// Held while refreshing or changing sign-ins. Dropping it lets the next process go.
pub struct Lock(#[allow(dead_code)] File);

impl Store {
    /// `UNMISSED_CONFIG_DIR`, or `unmissed` in `XDG_CONFIG_HOME` or `~/.config`.
    pub fn from_env() -> Result<Self, String> {
        let dir = match std::env::var_os("UNMISSED_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => match std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
                Some(config) => PathBuf::from(config).join("unmissed"),
                None => PathBuf::from(
                    std::env::var_os("HOME")
                        .ok_or("Set HOME, or UNMISSED_CONFIG_DIR to a folder for the CLI's sign-ins.")?,
                )
                .join(".config/unmissed"),
            },
        };

        Ok(Self { dir })
    }

    #[cfg(test)]
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("credentials.json")
    }

    pub fn load(&self) -> Result<Credentials, String> {
        match fs::read_to_string(self.path()) {
            Ok(text) => serde_json::from_str(&text).map_err(|error| {
                format!(
                    "Couldn't read {}: {error}. Delete it and run `unmissed login` again.",
                    self.path().display()
                )
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Credentials::default()),
            Err(error) => Err(format!("Couldn't read {}: {error}", self.path().display())),
        }
    }

    /// Replaces the file in one step, so another process never reads half of it.
    pub fn save(&self, credentials: &Credentials) -> Result<(), String> {
        self.make_dir()?;
        let path = self.path();
        let temporary = self.dir.join(format!("credentials.json.{}", std::process::id()));
        let fail = |error: std::io::Error| format!("Couldn't save your sign-in to {}: {error}", path.display());

        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(fail)?;
        let text = serde_json::to_string_pretty(credentials).map_err(|error| error.to_string())?;
        file.write_all(text.as_bytes()).map_err(fail)?;
        file.sync_all().map_err(fail)?;
        fs::rename(&temporary, &path).map_err(fail)
    }

    pub fn lock(&self) -> Result<Lock, String> {
        self.make_dir()?;
        let path = self.dir.join("credentials.lock");
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(|error| format!("Couldn't open {}: {error}", path.display()))?;
        file.lock()
            .map_err(|error| format!("Couldn't lock {}: {error}", path.display()))?;

        Ok(Lock(file))
    }

    fn make_dir(&self) -> Result<(), String> {
        let fail = |error: std::io::Error| format!("Couldn't create {}: {error}", self.dir.display());
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(fail)?;
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700)).map_err(fail)
    }

    /// A current access token for `server`. It's renewed when it's about to expire, or when the
    /// server turned `rejected` away, unless another process already renewed it.
    pub fn access_token(&self, server: &str, rejected: Option<&str>) -> Result<SignIn, Failure> {
        let saved = self.sign_in(server).map_err(Failure::ended)?;
        if saved.fresh() && rejected.is_none_or(|rejected| rejected != saved.access_token) {
            return Ok(saved);
        }

        let _lock = self.lock()?;
        let mut credentials = self.load()?;
        let Some(saved) = credentials.sign_ins.get(server).cloned() else {
            return Err(Failure::ended(not_signed_in(server)));
        };
        if saved.fresh() && rejected.is_none_or(|rejected| rejected != saved.access_token) {
            return Ok(saved);
        }

        match refresh(&saved) {
            Ok(renewed) => {
                credentials.sign_ins.insert(server.to_owned(), renewed.clone());
                self.save(&credentials)?;
                Ok(renewed)
            }
            Err(Refresh::Ended) => {
                credentials.forget(server);
                self.save(&credentials)?;
                Err(Failure::ended(format!(
                    "Your sign-in to {server} ended. Run `unmissed login {server}` to sign in again."
                )))
            }
            Err(Refresh::Failed(message)) => Err(Failure::new(message)),
        }
    }

    pub fn sign_in(&self, server: &str) -> Result<SignIn, String> {
        self.load()?
            .sign_ins
            .get(server)
            .cloned()
            .ok_or_else(|| not_signed_in(server))
    }
}

pub fn not_signed_in(server: &str) -> String {
    format!(
        "You're not signed in to {server}. Run `unmissed login {server}`, or set UNMISSED_TOKEN to an API token for scripts."
    )
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// What the token endpoint sends back.
#[derive(Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub scope: Option<String>,
}

#[derive(Deserialize)]
pub struct TokenError {
    pub error: String,
    pub error_description: Option<String>,
}

enum Refresh {
    /// The server won't renew it, so signing in again is the only way back.
    Ended,
    /// Couldn't renew it this time, like when the server can't be reached.
    Failed(String),
}

fn refresh(saved: &SignIn) -> Result<SignIn, Refresh> {
    let server = &saved.server;
    // A sign-in saved before the CLI checked where tokens go is only renewed on its own server.
    if !same_origin(&saved.token_endpoint, server) {
        return Err(Refresh::Ended);
    }
    let mut response = http::token_agent()
        .post(&saved.token_endpoint)
        .header("accept", "application/json")
        .send_form([
            ("grant_type", "refresh_token"),
            ("refresh_token", saved.refresh_token.as_str()),
            ("client_id", CLIENT_ID),
            ("resource", saved.resource.as_str()),
        ])
        .map_err(|error| {
            Refresh::Failed(http::certificate_problem(server, &error).unwrap_or_else(|| {
                format!("Couldn't reach {server} to renew your sign-in: {error}. Check your connection and try again.")
            }))
        })?;
    let status = response.status();
    let body = response.body_mut().read_to_string().unwrap_or_default();

    if status.is_success() {
        let tokens: Tokens = serde_json::from_str(&body)
            .map_err(|error| Refresh::Failed(format!("Unexpected answer from {server}: {error}")))?;
        return Ok(SignIn {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: now() + tokens.expires_in,
            scope: tokens.scope.unwrap_or_else(|| saved.scope.clone()),
            ..saved.clone()
        });
    }

    match serde_json::from_str::<TokenError>(&body) {
        Ok(error) if error.error == "invalid_grant" => Err(Refresh::Ended),
        _ if status.as_u16() == 429 => Err(Refresh::Failed(http::too_many(&response))),
        Ok(error) => Err(Refresh::Failed(format!(
            "{server} wouldn't renew your sign-in: {}",
            clean(&error.error_description.unwrap_or(error.error))
        ))),
        Err(_) => Err(Refresh::Failed(format!(
            "{server} had a problem renewing your sign-in ({status}). Try again in a moment."
        ))),
    }
}

#[cfg(test)]
pub use tests::{sign_in as test_sign_in, store_with as test_store_with, tempdir};

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;

    use serde_json::json;

    use super::*;
    use crate::test_server::{Reply, TestServer};

    pub fn sign_in(server: &str, expires_at: i64) -> SignIn {
        SignIn {
            server: server.to_owned(),
            token_endpoint: format!("{server}/oauth/token"),
            revocation_endpoint: Some(format!("{server}/oauth/revoke")),
            resource: format!("{server}/api/v1"),
            access_token: "unm_at_0".into(),
            refresh_token: "unm_rt_0".into(),
            expires_at,
            scope: "read write".into(),
        }
    }

    pub fn store_with(sign_in: SignIn) -> (tempdir::Dir, Store) {
        let dir = tempdir::Dir::new();
        let store = Store::at(dir.path().join("config"));
        let credentials = Credentials {
            default: Some(sign_in.server.clone()),
            sign_ins: BTreeMap::from([(sign_in.server.clone(), sign_in)]),
        };
        store.save(&credentials).unwrap();
        (dir, store)
    }

    /// A token endpoint that rotates refresh tokens and, like Unmissed, ends the sign-in when
    /// a used one comes back.
    fn rotating_server() -> (TestServer, Arc<Mutex<Vec<String>>>) {
        let used = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = used.clone();
        let server = TestServer::start(move |request| {
            let form = request.form();
            let token = form["refresh_token"].clone();
            let mut used = seen.lock().unwrap();
            if used.contains(&token) {
                return Reply::json(
                    400,
                    json!({"error": "invalid_grant", "error_description": "This refresh token was already used, so the app was disconnected."}),
                );
            }
            // Slow enough that copies racing without the lock would overlap.
            thread::sleep(std::time::Duration::from_millis(50));
            used.push(token);
            let next = used.len();
            Reply::json(
                200,
                json!({"access_token": format!("unm_at_{next}"), "refresh_token": format!("unm_rt_{next}"), "token_type": "Bearer", "expires_in": 3600, "scope": "read write"}),
            )
        });
        (server, used)
    }

    #[test]
    fn copies_of_the_cli_take_turns_to_refresh() {
        let (server, used) = rotating_server();
        let (_dir, store) = store_with(sign_in(&server.url, now() - 10));

        let start = Arc::new(Barrier::new(8));
        let copies: Vec<_> = (0..8)
            .map(|_| {
                // Each copy opens the files itself, as separate processes would.
                let store = Store::at(store.dir.clone());
                let server = server.url.clone();
                let start = start.clone();
                thread::spawn(move || {
                    start.wait();
                    store.access_token(&server, None).map(|sign_in| sign_in.access_token)
                })
            })
            .collect();
        let tokens: HashSet<String> = copies.into_iter().map(|copy| copy.join().unwrap().unwrap()).collect();

        assert_eq!(*used.lock().unwrap(), ["unm_rt_0"], "only one refresh");
        assert_eq!(tokens, HashSet::from(["unm_at_1".to_owned()]));
        let saved = store.sign_in(&server.url).unwrap();
        assert_eq!(saved.refresh_token, "unm_rt_1");
        assert!(saved.fresh());
    }

    #[test]
    fn a_fresh_token_is_used_without_refreshing() {
        let (server, used) = rotating_server();
        let (_dir, store) = store_with(sign_in(&server.url, now() + 3600));

        assert_eq!(store.access_token(&server.url, None).unwrap().access_token, "unm_at_0");
        assert!(used.lock().unwrap().is_empty());
    }

    #[test]
    fn a_rejected_token_is_renewed_once_even_by_two_copies() {
        let (server, used) = rotating_server();
        let (_dir, store) = store_with(sign_in(&server.url, now() + 3600));

        let first = store.access_token(&server.url, Some("unm_at_0")).unwrap();
        // The second copy was turned away with the same old token, but the first already renewed.
        let second = store.access_token(&server.url, Some("unm_at_0")).unwrap();

        assert_eq!(first.access_token, "unm_at_1");
        assert_eq!(second.access_token, "unm_at_1");
        assert_eq!(used.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_sign_in_the_server_ended_is_forgotten() {
        let server = TestServer::start(|_| {
            Reply::json(
                400,
                json!({"error": "invalid_grant", "error_description": "This app was disconnected. Connect again."}),
            )
        });
        let (_dir, store) = store_with(sign_in(&server.url, now() - 10));

        let error = store.access_token(&server.url, None).unwrap_err().message;

        assert_eq!(
            error,
            format!(
                "Your sign-in to {0} ended. Run `unmissed login {0}` to sign in again.",
                server.url
            )
        );
        assert!(store.load().unwrap().sign_ins.is_empty());
    }

    #[test]
    fn a_server_that_cant_be_reached_keeps_the_sign_in() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("http://127.0.0.1:{port}");
        let (_dir, store) = store_with(sign_in(&url, now() - 10));

        let error = store.access_token(&url, None).unwrap_err().message;

        assert!(error.starts_with("Couldn't reach"), "{error}");
        assert!(store.sign_in(&url).is_ok());
    }

    #[test]
    fn sign_ins_are_saved_where_only_their_owner_can_read_them() {
        let (_dir, store) = store_with(sign_in("https://hooks.example.com", now()));

        let file = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
        let dir = fs::metadata(&store.dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(file, 0o600);
        assert_eq!(dir, 0o700);
    }

    /// A temporary folder, removed when the test ends.
    pub mod tempdir {
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicU32, Ordering};

        pub struct Dir(PathBuf);

        impl Dir {
            pub fn new() -> Self {
                static NEXT: AtomicU32 = AtomicU32::new(0);
                let path = std::env::temp_dir().join(format!(
                    "unmissed-cli-test-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }

            pub fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
