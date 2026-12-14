//! HTTPS connector for the tracker transport.
//!
//! One rustls client configuration is built from the compiled-in `webpki`
//! roots with the `ring` provider. There is no OS root store, no client
//! certificate, no custom verifier and no plaintext fallback. ALPN offers
//! only `http/1.1`; TLS 1.2 and TLS 1.3 are both enabled.
//!
//! A DNS hostname is verified against its SANs and sent as SNI. An IP literal
//! is verified against an IP SAN and sends no SNI. Tests add one generated
//! root through the extra-roots constructor, which exists only in `#[cfg(test)]`
//! builds and is therefore unreachable from a release binary.

use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
use rustls::pki_types::CertificateDer;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use crate::tracker::{Host, TrackerError};

/// Builds the production connector from the compiled-in roots only.
pub(crate) fn connector() -> Result<TlsConnector, TrackerError> {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    build(roots)
}

/// Builds a connector that trusts the compiled-in roots plus `extra`.
///
/// Compiled only for tests so production code cannot add roots at runtime.
#[cfg(test)]
pub(crate) fn connector_with_extra_roots(
    extra: &[CertificateDer<'static>],
) -> Result<TlsConnector, TrackerError> {
    let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for certificate in extra {
        roots
            .add(certificate.clone())
            .map_err(|_| TrackerError::Tls)?;
    }
    build(roots)
}

/// Builds a client configuration from a root store.
fn build(roots: RootCertStore) -> Result<TlsConnector, TrackerError> {
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|_| TrackerError::Tls)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

/// Returns the ring provider chosen in ADR 0003.
///
/// `ring` is still supported but no longer the default provider in rustls
/// 0.23.48+, which marks this constructor deprecated because it has no
/// post-quantum key exchange. Post-quantum TLS is out of scope and aws-lc-rs
/// would add 751,928 bytes over ring.
pub(crate) fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    Arc::new(provider)
}

/// Returns the verification and SNI name for a tracker host.
///
/// DNS names are already lowercase with any trailing dot removed by [`Host`].
/// An IP literal uses its canonical form: an IPv4-mapped IPv6 address
/// verifies against the embedded IPv4 SAN and sends no SNI.
pub(crate) fn server_name(host: &Host) -> Result<ServerName<'static>, TrackerError> {
    match host {
        Host::Name(name) => ServerName::try_from(name.clone()).map_err(|_| TrackerError::Tls),
        Host::Ip(_) => {
            let address = host.canonical_ip().ok_or(TrackerError::Tls)?;
            Ok(ServerName::from(address))
        }
    }
}

/// Performs one TLS handshake over an already connected socket.
///
/// The handshake has its own timeout inside the hop budget. Every protocol or
/// certificate error is [`TrackerError::Tls`]; an elapsed handshake timer is
/// [`TrackerError::Timeout`].
pub(crate) async fn handshake(
    connector: &TlsConnector,
    host: &Host,
    stream: TcpStream,
    limit: Duration,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, TrackerError> {
    let name = server_name(host)?;
    match timeout(limit, connector.connect(name, stream)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(_)) => Err(TrackerError::Tls),
        Err(_) => Err(TrackerError::Timeout),
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use crate::tracker::Host;

    use super::server_name;

    #[test]
    fn a_dns_host_is_used_for_both_sni_and_verification() {
        let name = server_name(&Host::Name("tracker.example".to_string())).expect("server name");
        assert_eq!(name.to_str(), "tracker.example");
    }

    #[test]
    fn an_ip_literal_is_an_ip_server_name() {
        let v4 = server_name(&Host::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST))).expect("server name");
        assert_eq!(v4.to_str(), "127.0.0.1");

        let v6 = server_name(&Host::Ip(IpAddr::V6(Ipv6Addr::LOCALHOST))).expect("server name");
        assert_eq!(v6.to_str(), "::1");
    }

    #[test]
    fn an_ipv4_mapped_literal_uses_the_embedded_address() {
        let address: Ipv6Addr = "::ffff:127.0.0.1".parse().expect("mapped literal");
        let name = server_name(&Host::Ip(IpAddr::V6(address))).expect("server name");
        assert_eq!(name.to_str(), "127.0.0.1");
    }
}
