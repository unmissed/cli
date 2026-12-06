//! HTTP agents for each kind of call the CLI makes.

use std::sync::OnceLock;
use std::time::Duration;

use rustls::pki_types::CertificateDer;
use rustls::{CertificateError, Error as TlsError};
use ureq::Agent;
use ureq::config::ConfigBuilder;
use ureq::http::Response;
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use ureq::typestate::AgentScope;

use crate::output::count;

/// The server pings a quiet stream every 15 seconds, so a longer silence means the connection
/// died without closing, like a laptop waking from sleep, and it's time to reconnect.
pub const STREAM_SILENCE: Duration = Duration::from_secs(45);

pub fn agent() -> Agent {
    builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// For sending a sign-in's tokens: a redirect is an answer, never followed, so a token can't be
/// sent on to another address and a sign-in page can't pass for a success.
pub fn token_agent() -> Agent {
    builder()
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

pub fn stream_agent() -> Agent {
    builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(STREAM_SILENCE))
        .build()
        .into()
}

/// The local app gets exactly what was asked for: no redirects followed elsewhere, no proxy in
/// between, and a deadline so a hung handler can't stop the webhooks behind it.
pub fn forwarding_agent() -> Agent {
    builder()
        .max_redirects(0)
        .proxy(None)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}

/// Every agent hands back every status, so the CLI can say what went wrong in plain words, and
/// trusts what the system trusts.
fn builder() -> ConfigBuilder<AgentScope> {
    Agent::config_builder()
        .http_status_as_error(false)
        .tls_config(TlsConfig::builder().root_certs(trusted()).build())
}

/// The public certificate authorities the CLI ships with, and every one the system trusts, so a
/// server using a company's or homelab's own certificate authority works once that's trusted on
/// the machine. Read once, since every agent needs them.
fn trusted() -> RootCerts {
    static TRUSTED: OnceLock<RootCerts> = OnceLock::new();
    TRUSTED
        .get_or_init(|| with_system(rustls_native_certs::load_native_certs().certs))
        .clone()
}

fn with_system(system: Vec<CertificateDer<'static>>) -> RootCerts {
    let owned = |cert: &CertificateDer| Certificate::from_der(cert).to_owned();
    bundled().map(owned).chain(system.iter().map(owned)).into()
}

/// The public certificate authorities the CLI ships with, less any that Mozilla trusts only for
/// some names. A plain certificate can't carry that limit, so trusting one would trust it for
/// every name.
fn bundled() -> impl Iterator<Item = &'static CertificateDer<'static>> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter(|cert| !limited_to_some_names(cert))
}

fn limited_to_some_names(cert: &CertificateDer) -> bool {
    webpki::anchor_from_trusted_cert(cert).is_ok_and(|anchor| {
        webpki_roots::TLS_SERVER_ROOTS.iter().any(|limited| {
            limited.name_constraints.is_some()
                && limited.subject == anchor.subject
                && limited.subject_public_key_info == anchor.subject_public_key_info
        })
    })
}

/// What to do when `server`'s certificate doesn't check out, or `None` when the call failed for
/// another reason.
pub fn certificate_problem(server: &str, error: &ureq::Error) -> Option<String> {
    certificate_advice(server, error, trust_override())
}

/// The variable that makes the CLI read trusted certificates from somewhere other than the
/// system's, as `rustls_native_certs` does.
fn trust_override() -> Option<&'static str> {
    if std::env::var_os("SSL_CERT_FILE").is_some() {
        Some("SSL_CERT_FILE")
    } else if std::env::var_os("SSL_CERT_DIR").is_some_and(|dir| !dir.is_empty()) {
        Some("SSL_CERT_DIR")
    } else {
        None
    }
}

fn certificate_advice(server: &str, error: &ureq::Error, trust_override: Option<&str>) -> Option<String> {
    let tls = match error {
        ureq::Error::Rustls(tls) => tls,
        ureq::Error::Io(io) => io.get_ref()?.downcast_ref::<TlsError>()?,
        _ => return None,
    };
    let TlsError::InvalidCertificate(problem) = tls else {
        return None;
    };

    Some(match problem {
        CertificateError::UnknownIssuer => match trust_override {
            None => format!(
                "This computer doesn't trust the certificate {server} uses. If it's from your own certificate authority, add that to your system's trusted certificates and try again."
            ),
            Some(variable) => format!(
                "This computer doesn't trust the certificate {server} uses. {variable} is set, so the CLI isn't reading your system's trusted certificates. If the certificate is from your own certificate authority, add that where {variable} points or unset {variable}, then try again."
            ),
        },
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => format!(
            "The certificate {server} uses is for a different address. Check the address, or ask whoever runs the server."
        ),
        CertificateError::Expired
        | CertificateError::ExpiredContext { .. }
        | CertificateError::NotValidYet
        | CertificateError::NotValidYetContext { .. } => format!(
            "The certificate {server} uses has expired or isn't valid yet. Check your computer's clock, or ask whoever runs the server to renew it."
        ),
        problem => {
            format!("The certificate {server} uses isn't valid ({problem}). Ask whoever runs the server to check it.")
        }
    })
}

/// The seconds a `429` asks to wait.
pub fn retry_after<B>(response: &Response<B>) -> Option<u64> {
    response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
}

pub fn too_many<B>(response: &Response<B>) -> String {
    match retry_after(response) {
        Some(seconds) => format!(
            "Too many requests. Wait {} and try again.",
            count(seconds.max(1), "second")
        ),
        None => "Too many requests. Wait a minute and try again.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use rustls::pki_types::pem::PemObject;
    use serde_json::json;

    use super::*;
    use crate::test_server::{PrivateCa, Reply, TestServer};

    fn trusting(roots: RootCerts) -> Agent {
        Agent::config_builder()
            .tls_config(TlsConfig::builder().root_certs(roots).build())
            .build()
            .into()
    }

    #[test]
    fn trusts_a_certificate_authority_the_system_trusts() {
        let ca = PrivateCa::new();
        let server = TestServer::start_tls(&ca, |_| Reply::json(200, json!({})));

        let certificate = CertificateDer::from_pem_slice(ca.pem.as_bytes()).unwrap();

        let response = trusting(with_system(vec![certificate]))
            .get(&server.url)
            .call()
            .unwrap();

        assert_eq!(response.status(), 200);
    }

    #[test]
    fn trusts_the_public_certificate_authorities_for_no_more_names_than_before() {
        let RootCerts::Specific(roots) = with_system(Vec::new()) else {
            panic!("expected specific roots");
        };
        let unlimited: Vec<_> = webpki_roots::TLS_SERVER_ROOTS
            .iter()
            .filter(|anchor| anchor.name_constraints.is_none())
            .collect();

        assert!(unlimited.len() < webpki_roots::TLS_SERVER_ROOTS.len());
        assert_eq!(roots.len(), unlimited.len());
        for root in roots.iter() {
            let der = CertificateDer::from(root.der());
            let anchor = webpki::anchor_from_trusted_cert(&der).unwrap();
            assert!(unlimited.contains(&&anchor), "{anchor:?}");
        }
    }

    #[test]
    fn says_how_to_trust_a_certificate_authority_the_system_doesnt() {
        let ca = PrivateCa::new();
        let server = TestServer::start_tls(&ca, |_| Reply::json(200, json!({})));

        let error = agent().get(&server.url).call().unwrap_err();

        assert_eq!(
            certificate_advice(&server.url, &error, None).unwrap(),
            format!(
                "This computer doesn't trust the certificate {} uses. If it's from your own certificate authority, add that to your system's trusted certificates and try again.",
                server.url
            )
        );
        assert_eq!(
            certificate_advice(&server.url, &error, Some("SSL_CERT_DIR")).unwrap(),
            format!(
                "This computer doesn't trust the certificate {} uses. SSL_CERT_DIR is set, so the CLI isn't reading your system's trusted certificates. If the certificate is from your own certificate authority, add that where SSL_CERT_DIR points or unset SSL_CERT_DIR, then try again.",
                server.url
            )
        );
        assert!(server.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn says_what_else_is_wrong_with_a_certificate() {
        let problem = |problem| {
            certificate_advice(
                "https://hooks.example.com",
                &TlsError::InvalidCertificate(problem).into(),
                None,
            )
        };

        assert_eq!(
            problem(CertificateError::NotValidForName).unwrap(),
            "The certificate https://hooks.example.com uses is for a different address. Check the address, or ask whoever runs the server."
        );
        assert_eq!(
            problem(CertificateError::Expired).unwrap(),
            "The certificate https://hooks.example.com uses has expired or isn't valid yet. Check your computer's clock, or ask whoever runs the server to renew it."
        );
        assert_eq!(
            problem(CertificateError::Revoked).unwrap(),
            "The certificate https://hooks.example.com uses isn't valid (Revoked). Ask whoever runs the server to check it."
        );
        assert_eq!(
            certificate_problem("https://hooks.example.com", &ureq::Error::ConnectionFailed),
            None
        );
    }
}
