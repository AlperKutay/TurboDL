//! HTTP clients that work on a system without a CA store. reqwest checks HTTPS servers against the system's
//! certificates and refuses to build a client when it finds none (a bare Linux without `ca-certificates`, e.g. an
//! AppImage started there): the app would stop at start. Then the client is built again with the Mozilla roots
//! TurboDL carries ([`bundled_roots`]): HTTPS is still verified, against that list. The app says so once.

use std::sync::Once;

use reqwest::{Certificate, Client, ClientBuilder};

/// The note on stderr when the system has no CA store (followed by reqwest's error).
pub const NO_SYSTEM_CERTIFICATES: &str = "No CA certificates on this system (install ca-certificates): HTTPS uses TurboDL's built-in list.";

/// The client `make` describes; when it can't be built (the system's CA store can't be read), the same client with
/// [`bundled_roots`] only, and a note on stderr naming the first error. Fails only when that one can't be built
/// either.
pub fn build_client(make: impl Fn() -> ClientBuilder) -> reqwest::Result<Client> {
    build(make, true)
}

/// [`build_client`] without the note, for a client that only speaks plain HTTP to this machine (the command line's,
/// to the app): HTTPS roots don't concern it, and it is built on every command.
pub fn build_local_client(make: impl Fn() -> ClientBuilder) -> reqwest::Result<Client> {
    build(make, false)
}

fn build(make: impl Fn() -> ClientBuilder, note: bool) -> reqwest::Result<Client> {
    match make().build() {
        Ok(client) => Ok(client),
        Err(err) => {
            if note {
                static NOTE: Once = Once::new();
                NOTE.call_once(|| eprintln!("{NO_SYSTEM_CERTIFICATES} ({err})"));
            }
            with_bundled_roots(make()).build()
        }
    }
}

/// `builder` trusting [`bundled_roots`] only.
fn with_bundled_roots(builder: ClientBuilder) -> ClientBuilder {
    builder.tls_certs_only(bundled_roots())
}

/// The Mozilla root certificates (webpki-root-certs) built into TurboDL.
pub fn bundled_roots() -> Vec<Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| Certificate::from_der(der).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use turbodl_testkit::{FileSpec, TestServer};

    #[test]
    fn the_bundled_roots_are_the_mozilla_list() {
        let roots = bundled_roots();
        assert_eq!(roots.len(), webpki_root_certs::TLS_SERVER_ROOT_CERTS.len());
        assert!(roots.len() > 100);
    }

    #[test]
    fn a_client_is_built_as_described() {
        assert!(build_client(|| Client::builder().no_proxy()).is_ok());
        assert!(build_local_client(|| Client::builder().no_proxy()).is_ok());
    }

    /// The fallback still verifies: a server whose certificate no root vouches for (self-signed) is refused, while
    /// plain HTTP works.
    #[tokio::test]
    async fn the_bundled_roots_client_still_refuses_an_untrusted_certificate() {
        let client = with_bundled_roots(Client::builder().no_proxy())
            .build()
            .unwrap();
        let tls = TestServer::start_tls().await;
        tls.set_file("/a.bin", FileSpec::new(b"secret".to_vec()));
        let refused = client.get(tls.url("/a.bin")).send().await;
        let err = refused.expect_err("a self-signed certificate must be refused");
        assert!(err.is_connect() || err.is_request(), "{err:?}");

        let plain = TestServer::start().await;
        plain.set_file("/a.bin", FileSpec::new(b"open".to_vec()));
        let answer = client.get(plain.url("/a.bin")).send().await.unwrap();
        assert_eq!(answer.bytes().await.unwrap().as_ref(), b"open");
    }
}
