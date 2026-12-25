//! HTTP clients that also start where the system has no CA certificates.

use reqwest::{Certificate, Client, ClientBuilder};

/// Build a client from `builder`, trusting the system's CA certificates.
///
/// Slim container images ship none, and the TLS setup then refuses to start
/// even for plain HTTP. Mozilla's root list, compiled in, stands in for them.
///
/// # Errors
/// Fails when the client cannot start with either set of certificates.
pub(crate) fn build_client(builder: impl Fn() -> ClientBuilder) -> reqwest::Result<Client> {
    builder().build().or_else(|error| {
        tracing::debug!(%error, "retrying the HTTP client with bundled CA certificates");
        with_bundled_roots(builder()).build()
    })
}

fn with_bundled_roots(builder: ClientBuilder) -> ClientBuilder {
    builder.tls_certs_only(
        webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .filter_map(|root| Certificate::from_der(root).ok()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_certificates_are_enough_to_start_a_client() {
        assert!(webpki_root_certs::TLS_SERVER_ROOT_CERTS.len() > 50);
        assert!(with_bundled_roots(Client::builder()).build().is_ok());
    }
}
