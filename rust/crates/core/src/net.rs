//! HTTP clients that work on a system without a CA store. reqwest checks HTTPS servers against the system's
//! certificates and refuses to build a client when it finds none (a bare Linux without `ca-certificates`, e.g. an
//! AppImage started there): the app would stop at start. Then the client is built again with the Mozilla roots
//! TurboDL carries ([`bundled_roots`]), and a note says so once.

use std::sync::Once;

use reqwest::{Certificate, Client, ClientBuilder};

/// The note on stderr when the system has no CA store.
pub const NO_SYSTEM_CERTIFICATES: &str = "No CA certificates on this system (install ca-certificates): HTTPS uses TurboDL's built-in list.";

/// The client `make` describes; when the system's CA store can't be read, the same client with [`bundled_roots`].
/// Fails only when that one can't be built either.
pub fn build_client(make: impl Fn() -> ClientBuilder) -> reqwest::Result<Client> {
    match make().build() {
        Ok(client) => Ok(client),
        Err(_) => {
            static NOTE: Once = Once::new();
            NOTE.call_once(|| eprintln!("{NO_SYSTEM_CERTIFICATES}"));
            make().tls_certs_only(bundled_roots()).build()
        }
    }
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

    #[test]
    fn the_bundled_roots_are_the_mozilla_list() {
        let roots = bundled_roots();
        assert_eq!(roots.len(), webpki_root_certs::TLS_SERVER_ROOT_CERTS.len());
        assert!(roots.len() > 100);
    }

    #[test]
    fn a_client_with_only_the_bundled_roots_builds() {
        assert!(
            Client::builder()
                .tls_certs_only(bundled_roots())
                .build()
                .is_ok()
        );
    }

    #[test]
    fn a_client_the_system_can_verify_for_is_built_as_asked() {
        assert!(build_client(|| Client::builder().no_proxy()).is_ok());
    }
}
