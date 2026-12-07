//! The CLI trusts the certificate authorities the system trusts. `SSL_CERT_FILE` stands in for the
//! system's trusted certificates, as it does for every program that reads them.

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::json;

#[allow(dead_code)]
#[path = "../src/test_server.rs"]
mod test_server;

use test_server::{PrivateCa, Reply, TestServer};

/// Runs `unmissed whoami` against `server` on a system that trusts only the certificates in `trusted`.
fn whoami(name: &str, server: &TestServer, trusted: &str) -> Output {
    let dir = std::env::temp_dir().join(format!("unmissed-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let certs: PathBuf = dir.join("trusted.pem");
    std::fs::write(&certs, trusted).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_unmissed"))
        .arg("whoami")
        .env("UNMISSED_URL", &server.url)
        .env("UNMISSED_TOKEN", "unm_test")
        .env("UNMISSED_CONFIG_DIR", &dir)
        .env("SSL_CERT_FILE", &certs)
        .env_remove("SSL_CERT_DIR")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    output
}

fn me() -> impl Fn(&test_server::Request) -> Reply {
    |_| {
        Reply::json(
            200,
            json!({"name": "Sam", "email": "sam@example.com", "role": "admin", "access": "full", "via": {"kind": "api_token", "id": "tok_01m8qtdwp0f6z8p94yf18m8tf0", "name": "CI"}}),
        )
    }
}

#[test]
fn trusts_a_certificate_authority_added_to_the_system() {
    let ca = PrivateCa::new();
    let server = TestServer::start_tls(&ca, me());

    let output = whoami("trusted", &server, &ca.pem);

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(stdout.contains("Person  Sam (sam@example.com), admin"), "{stdout}");
}

#[test]
fn says_how_to_trust_a_certificate_authority_the_system_doesnt() {
    let ca = PrivateCa::new();
    let server = TestServer::start_tls(&ca, me());

    let output = whoami("untrusted", &server, "");

    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "This computer doesn't trust the certificate {} uses. SSL_CERT_FILE is set, so the CLI isn't reading your system's trusted certificates. If the certificate is from your own certificate authority, add that where SSL_CERT_FILE points or unset SSL_CERT_FILE, then try again.\n",
            server.url
        )
    );
    assert!(server.requests.lock().unwrap().is_empty());
}
