use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::bencode::{self, Value};
use crate::metainfo::InfoHash;
use crate::tracker::{
    AnnounceEvent, AnnounceRequest, AnnounceStats, RedirectPolicy, SystemResolver, TargetPolicy,
    TrackerError, TrackerTransport, TrackerUrl,
};

use super::{
    ANNOUNCE_BUDGET, Budgets, CONNECT_TIMEOUT, HOP_BUDGET, HttpTransport, MAX_REDIRECTS,
    STOPPED_BUDGET, TLS_HANDSHAKE_TIMEOUT,
};

fn transport() -> HttpTransport {
    HttpTransport::new(Arc::new(SystemResolver::new()), TargetPolicy::new(true))
}

fn body(entries: Vec<(&[u8], Value<'_>)>) -> Vec<u8> {
    bencode::encode(&Value::dict(entries).expect("dictionary")).expect("bencode")
}

fn ok_response() -> Vec<u8> {
    let payload = body(vec![
        (b"interval".as_slice(), Value::int(1800)),
        (b"peers".as_slice(), Value::bytes(b"")),
    ]);
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
        payload.len()
    )
    .into_bytes();
    response.extend_from_slice(&payload);
    response
}

fn raw_response(status_line: &str, extra_headers: &str, payload: &[u8]) -> Vec<u8> {
    let mut response = format!("{status_line}\r\n{extra_headers}\r\n").into_bytes();
    response.extend_from_slice(payload);
    response
}

fn redirect(status: u16, location: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status} Moved\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n")
        .into_bytes()
}

fn announce_request(url: TrackerUrl, event: AnnounceEvent) -> AnnounceRequest {
    AnnounceRequest::new(
        url,
        InfoHash::from_bytes([0x11; 20]),
        [b'p'; 20],
        51413,
        AnnounceStats::default(),
        event,
        7,
        None,
        RedirectPolicy::Public,
    )
}

struct FakeTracker {
    address: SocketAddr,
    handle: JoinHandle<Vec<Vec<u8>>>,
}

impl FakeTracker {
    async fn start(responses: Vec<Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake tracker");
        let address = listener.local_addr().expect("fake tracker address");
        let handle = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                while let Ok(read) = socket.read(&mut buffer).await {
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                requests.push(request);
                let _ = socket.write_all(&response).await;
                let _ = socket.shutdown().await;
            }
            requests
        });
        Self { address, handle }
    }

    fn url(&self, path: &str) -> TrackerUrl {
        TrackerUrl::parse(&format!("http://{}{path}", self.address)).expect("tracker URL")
    }

    async fn requests(self) -> Vec<Vec<u8>> {
        self.handle.await.expect("fake tracker task")
    }
}

#[tokio::test]
async fn announces_and_decodes_the_response() {
    let tracker = FakeTracker::start(vec![ok_response()]).await;
    let response = transport()
        .announce(announce_request(
            tracker.url("/announce"),
            AnnounceEvent::Started,
        ))
        .await
        .expect("announce");

    assert_eq!(response.interval, Duration::from_secs(1800));
    assert!(response.peers.is_empty());

    let requests = tracker.requests().await;
    assert_eq!(requests.len(), 1);
    let request = String::from_utf8_lossy(&requests[0]);
    assert!(request.starts_with("GET /announce?info_hash="), "{request}");
    assert!(request.contains("&peer_id=pppppppppppppppppppp&port=51413"));
    assert!(request.contains("&compact=1&event=started&numwant=50"));
    assert!(request.contains("\r\nUser-Agent: bt-app/0.1\r\n"));
    assert!(request.contains("\r\nConnection: close\r\n"));
    assert!(request.ends_with("\r\n\r\n"));
}

#[tokio::test]
async fn follows_an_absolute_path_redirect() {
    let tracker = FakeTracker::start(vec![redirect(302, "/next?x=1"), ok_response()]).await;
    let response = transport()
        .announce(announce_request(
            tracker.url("/announce"),
            AnnounceEvent::None,
        ))
        .await
        .expect("announce");

    assert_eq!(response.interval, Duration::from_secs(1800));
    let requests = tracker.requests().await;
    assert_eq!(requests.len(), 2);
    let second = String::from_utf8_lossy(&requests[1]);
    assert!(
        second.starts_with("GET /next?x=1&info_hash="),
        "the retained query is extended: {second}"
    );
}

#[tokio::test]
async fn follows_an_absolute_url_redirect_to_the_same_server() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake tracker");
    let address = listener.local_addr().expect("address");
    let handle = tokio::spawn({
        let location = format!("http://{address}/second");
        async move {
            let mut requests = Vec::new();
            for response in [redirect(301, &location), ok_response()] {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let mut buffer = [0u8; 4096];
                let read = socket.read(&mut buffer).await.expect("request");
                requests.push(buffer[..read].to_vec());
                let _ = socket.write_all(&response).await;
                let _ = socket.shutdown().await;
            }
            requests
        }
    });

    let url = TrackerUrl::parse(&format!("http://{address}/announce")).expect("URL");
    let response = transport()
        .announce(announce_request(url, AnnounceEvent::None))
        .await
        .expect("announce");

    assert_eq!(response.interval, Duration::from_secs(1800));
    let requests = handle.await.expect("server");
    assert_eq!(requests.len(), 2);
    assert!(String::from_utf8_lossy(&requests[0]).starts_with("GET /announce?"));
    assert!(String::from_utf8_lossy(&requests[1]).starts_with("GET /second?"));
}

#[tokio::test]
async fn follows_at_most_five_redirects() {
    let tracker = FakeTracker::start(vec![redirect(302, "/loop"); MAX_REDIRECTS + 1]).await;
    let error = transport()
        .announce(announce_request(
            tracker.url("/announce"),
            AnnounceEvent::None,
        ))
        .await
        .unwrap_err();

    assert_eq!(error, TrackerError::Redirect);
    assert_eq!(tracker.requests().await.len(), MAX_REDIRECTS + 1);
}

#[tokio::test]
async fn a_cross_host_redirect_is_rejected_for_a_private_torrent() {
    let tracker = FakeTracker::start(vec![redirect(302, "http://127.0.0.2:9/other")]).await;
    let mut request = announce_request(tracker.url("/announce"), AnnounceEvent::None);
    request.redirect = RedirectPolicy::SameHostOnly;

    assert_eq!(
        transport().announce(request).await.unwrap_err(),
        TrackerError::Redirect
    );
}

#[tokio::test]
async fn terminal_statuses_are_reported_without_a_body() {
    for status in [304, 404, 500] {
        let tracker = FakeTracker::start(vec![raw_response(
            &format!("HTTP/1.1 {status} Terminal"),
            "Content-Length: 0\r\n",
            b"",
        )])
        .await;
        assert_eq!(
            transport()
                .announce(announce_request(tracker.url("/a"), AnnounceEvent::None))
                .await
                .unwrap_err(),
            TrackerError::HttpStatus(status),
            "status {status}"
        );
        assert_eq!(tracker.requests().await.len(), 1);
    }
}

#[tokio::test]
async fn a_chunked_response_is_decoded() {
    let payload = body(vec![(b"interval".as_slice(), Value::int(900))]);
    let mut payload_chunks = Vec::new();
    for chunk in payload.chunks(5) {
        payload_chunks.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        payload_chunks.extend_from_slice(chunk);
        payload_chunks.extend_from_slice(b"\r\n");
    }
    payload_chunks.extend_from_slice(b"0\r\n\r\n");

    let tracker = FakeTracker::start(vec![raw_response(
        "HTTP/1.1 200 OK",
        "Transfer-Encoding: chunked\r\n",
        &payload_chunks,
    )])
    .await;
    let response = transport()
        .announce(announce_request(tracker.url("/a"), AnnounceEvent::None))
        .await
        .expect("chunked announce");

    assert_eq!(response.interval, Duration::from_secs(900));
}

#[tokio::test]
async fn a_close_delimited_http_1_0_response_is_decoded() {
    let payload = body(vec![(b"interval".as_slice(), Value::int(1200))]);
    let tracker = FakeTracker::start(vec![raw_response("HTTP/1.0 200 OK", "", &payload)]).await;
    let response = transport()
        .announce(announce_request(tracker.url("/a"), AnnounceEvent::None))
        .await
        .expect("close-delimited announce");

    assert_eq!(response.interval, Duration::from_secs(1200));
}

#[tokio::test]
async fn conflicting_framing_is_malformed() {
    let tracker = FakeTracker::start(vec![raw_response(
        "HTTP/1.1 200 OK",
        "Content-Length: 1\r\nTransfer-Encoding: chunked\r\n",
        b"",
    )])
    .await;

    assert_eq!(
        transport()
            .announce(announce_request(tracker.url("/a"), AnnounceEvent::None))
            .await
            .unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[tokio::test]
async fn a_truncated_body_is_malformed() {
    let tracker = FakeTracker::start(vec![raw_response(
        "HTTP/1.1 200 OK",
        "Content-Length: 100\r\n",
        b"short",
    )])
    .await;

    assert_eq!(
        transport()
            .announce(announce_request(tracker.url("/a"), AnnounceEvent::None))
            .await
            .unwrap_err(),
        TrackerError::MalformedResponse
    );
}

#[tokio::test]
async fn an_oversized_declared_body_is_too_large() {
    let tracker = FakeTracker::start(vec![raw_response(
        "HTTP/1.1 200 OK",
        &format!(
            "Content-Length: {}\r\n",
            crate::tracker::MAX_RESPONSE_BYTES + 1
        ),
        b"",
    )])
    .await;

    assert_eq!(
        transport()
            .announce(announce_request(tracker.url("/a"), AnnounceEvent::None))
            .await
            .unwrap_err(),
        TrackerError::TooLarge
    );
}

#[tokio::test]
async fn a_tracker_failure_reason_is_rejected() {
    let payload = body(vec![(
        b"failure reason".as_slice(),
        Value::bytes(b"no peers"),
    )]);
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
        payload.len()
    )
    .into_bytes();
    response.extend_from_slice(&payload);

    let tracker = FakeTracker::start(vec![response]).await;
    assert!(matches!(
        transport()
            .announce(announce_request(tracker.url("/a"), AnnounceEvent::None))
            .await
            .unwrap_err(),
        TrackerError::Rejected { .. }
    ));
}

#[tokio::test]
async fn a_refused_connection_is_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    drop(listener);

    let url = TrackerUrl::parse(&format!("http://{address}/announce")).expect("URL");
    assert_eq!(
        transport()
            .announce(announce_request(url, AnnounceEvent::None))
            .await
            .unwrap_err(),
        TrackerError::Connect
    );
}

#[cfg(not(feature = "https"))]
#[tokio::test]
async fn https_is_unsupported_without_the_feature() {
    let url = TrackerUrl::parse("https://127.0.0.1:9/announce").expect("URL");
    assert_eq!(
        transport()
            .announce(announce_request(url, AnnounceEvent::None))
            .await
            .unwrap_err(),
        TrackerError::UnsupportedScheme
    );
}

#[tokio::test]
async fn a_reset_on_a_close_delimited_body_is_not_an_eof() {
    // The body is complete bencode, but the close-delimited framing is only
    // complete on a clean EOF. A reset must fail the attempt, not be treated
    // as the end of the body.
    let payload = body(vec![(b"interval".as_slice(), Value::int(900))]);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake tracker");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buffer = [0u8; 4096];
        let mut request = Vec::new();
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut buffer).await.expect("request");
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
        }
        let mut response = b"HTTP/1.0 200 OK\r\n\r\n".to_vec();
        response.extend_from_slice(&payload);
        socket.write_all(&response).await.expect("response");
        socket.set_zero_linger().expect("zero linger");
        drop(socket);
    });

    let url = TrackerUrl::parse(&format!("http://{address}/announce")).expect("URL");
    let error = transport()
        .announce(announce_request(url, AnnounceEvent::None))
        .await
        .unwrap_err();

    assert!(
        matches!(
            error,
            TrackerError::Connect | TrackerError::Io { .. } | TrackerError::MalformedResponse
        ),
        "a reset is not a clean EOF: {error:?}"
    );
    server.await.expect("server");
}

#[tokio::test]
async fn a_redirect_without_a_location_is_malformed() {
    let tracker = FakeTracker::start(vec![raw_response(
        "HTTP/1.1 302 Found",
        "Content-Length: 0\r\n",
        b"",
    )])
    .await;

    assert_eq!(
        transport()
            .announce(announce_request(tracker.url("/a"), AnnounceEvent::None))
            .await
            .unwrap_err(),
        TrackerError::MalformedResponse
    );
    assert_eq!(tracker.requests().await.len(), 1);
}

#[tokio::test]
async fn a_malformed_redirect_location_is_invalid() {
    let tracker = FakeTracker::start(vec![redirect(302, "/bad%zz")]).await;

    assert_eq!(
        transport()
            .announce(announce_request(tracker.url("/a"), AnnounceEvent::None))
            .await
            .unwrap_err(),
        TrackerError::InvalidUrl
    );
    assert_eq!(tracker.requests().await.len(), 1);
}

#[tokio::test]
async fn a_slow_response_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buffer = [0u8; 1024];
        let _ = socket.read(&mut buffer).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    });

    let transport = HttpTransport::with_budgets(
        Arc::new(SystemResolver::new()),
        TargetPolicy::new(true),
        Budgets {
            announce: Duration::from_millis(200),
            hop: Duration::from_millis(100),
            connect: Duration::from_millis(50),
            handshake: Duration::from_millis(50),
        },
    );
    let url = TrackerUrl::parse(&format!("http://{address}/announce")).expect("URL");
    assert_eq!(
        transport
            .announce(announce_request(url, AnnounceEvent::None))
            .await
            .unwrap_err(),
        TrackerError::Timeout
    );
    server.abort();
}

#[test]
fn the_documented_budgets_are_declared() {
    let transport = transport();

    assert_eq!(ANNOUNCE_BUDGET, Duration::from_secs(60));
    assert_eq!(HOP_BUDGET, Duration::from_secs(30));
    assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(10));
    assert_eq!(TLS_HANDSHAKE_TIMEOUT, Duration::from_secs(10));
    assert_eq!(STOPPED_BUDGET, Duration::from_secs(2));
    assert_eq!(transport.max_duration(AnnounceEvent::None), ANNOUNCE_BUDGET);
    assert_eq!(
        transport.max_duration(AnnounceEvent::Started),
        ANNOUNCE_BUDGET
    );
    assert_eq!(
        transport.max_duration(AnnounceEvent::Stopped),
        STOPPED_BUDGET
    );
}

#[cfg(feature = "https")]
mod tls_tests {
    use std::future::Future;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::pin::Pin;
    use std::sync::Arc;
    use std::time::Duration;

    use rcgen::{
        BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, SanType, date_time_ymd,
    };
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    use crate::tracker::http::tls;
    use crate::tracker::{
        AnnounceEvent, AnnounceRequest, Host, Resolver, TargetPolicy, TrackerError,
        TrackerTransport, TrackerUrl,
    };

    use super::super::{Budgets, HttpTransport};
    use super::{FakeTracker, announce_request, ok_response, redirect};

    /// Resolves every tracker host to a fixed loopback address on the
    /// requested port, so DNS names like `localhost` reach the test listener.
    struct LoopbackResolver {
        address: IpAddr,
    }

    impl Resolver for LoopbackResolver {
        fn resolve<'a>(
            &'a self,
            _host: &'a Host,
            port: u16,
            _policy: TargetPolicy,
        ) -> Pin<Box<dyn Future<Output = Result<SocketAddr, TrackerError>> + Send + 'a>> {
            let address = self.address;
            Box::pin(async move { Ok(SocketAddr::new(address, port)) })
        }
    }

    fn resolver() -> Arc<LoopbackResolver> {
        Arc::new(LoopbackResolver {
            address: IpAddr::V4(Ipv4Addr::LOCALHOST),
        })
    }

    /// A throwaway CA and the leaves it signs.
    struct TestPki {
        ca_certificate: CertificateDer<'static>,
        ca_params: CertificateParams,
        ca_key: KeyPair,
    }

    impl TestPki {
        fn new() -> Self {
            let mut params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            params
                .distinguished_name
                .push(DnType::CommonName, "bt-app test CA");
            let key = KeyPair::generate().expect("CA key");
            let certificate = params.self_signed(&key).expect("CA certificate");
            Self {
                ca_certificate: certificate.der().clone(),
                ca_params: params,
                ca_key: key,
            }
        }

        fn anchor(&self) -> CertificateDer<'static> {
            self.ca_certificate.clone()
        }

        fn issue(
            &self,
            params: CertificateParams,
        ) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
            let key = KeyPair::generate().expect("leaf key");
            let issuer = Issuer::from_params(&self.ca_params, &self.ca_key);
            let certificate = params.signed_by(&key, &issuer).expect("leaf certificate");
            let key = PrivatePkcs8KeyDer::from(key.serialize_der()).into();
            (certificate.der().clone(), key)
        }

        fn dns_leaf(&self, name: &str) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
            let mut params = CertificateParams::new(vec![name.to_string()]).expect("leaf params");
            params
                .distinguished_name
                .push(DnType::CommonName, "bt-app test tracker");
            self.issue(params)
        }

        fn ip_leaf(&self, address: IpAddr) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
            let mut params = CertificateParams::new(Vec::<String>::new()).expect("leaf params");
            params.subject_alt_names = vec![SanType::IpAddress(address)];
            params
                .distinguished_name
                .push(DnType::CommonName, "bt-app test tracker");
            self.issue(params)
        }

        fn expired_leaf(&self, name: &str) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
            let mut params = CertificateParams::new(vec![name.to_string()]).expect("leaf params");
            params.not_before = date_time_ymd(2020, 1, 1);
            params.not_after = date_time_ymd(2021, 1, 1);
            params
                .distinguished_name
                .push(DnType::CommonName, "bt-app test tracker");
            self.issue(params)
        }

        fn cn_only_leaf(&self, name: &str) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
            let mut params = CertificateParams::new(Vec::<String>::new()).expect("leaf params");
            params.distinguished_name.push(DnType::CommonName, name);
            self.issue(params)
        }
    }

    fn server_config(
        certificate: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    ) -> rustls::ServerConfig {
        let mut config = rustls::ServerConfig::builder_with_provider(tls::provider())
            .with_safe_default_protocol_versions()
            .expect("server protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .expect("server certificate");
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config
    }

    type Recorded = (Vec<Vec<u8>>, Option<Vec<u8>>);

    struct TlsTracker {
        address: SocketAddr,
        handle: JoinHandle<Recorded>,
    }

    impl TlsTracker {
        async fn start(
            responses: Vec<Vec<u8>>,
            certificate: CertificateDer<'static>,
            key: PrivateKeyDer<'static>,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind TLS tracker");
            let address = listener.local_addr().expect("TLS tracker address");
            let acceptor = TlsAcceptor::from(Arc::new(server_config(certificate, key)));
            let handle = tokio::spawn(async move {
                let mut requests = Vec::new();
                let mut alpn = None;
                for response in responses {
                    let Ok((socket, _)) = listener.accept().await else {
                        break;
                    };
                    let Ok(mut stream) = acceptor.accept(socket).await else {
                        break;
                    };
                    if alpn.is_none() {
                        alpn = stream.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
                    }
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    while let Ok(read) = stream.read(&mut buffer).await {
                        if read == 0 {
                            break;
                        }
                        request.extend_from_slice(&buffer[..read]);
                        if request.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    requests.push(request);
                    let _ = stream.write_all(&response).await;
                    let _ = stream.shutdown().await;
                }
                (requests, alpn)
            });
            Self { address, handle }
        }

        async fn finish(self) -> Recorded {
            self.handle.await.expect("TLS tracker task")
        }
    }

    fn test_client(pki: &TestPki) -> HttpTransport {
        let connector: TlsConnector =
            tls::connector_with_extra_roots(&[pki.anchor()]).expect("test connector");
        HttpTransport::with_tls(
            resolver(),
            TargetPolicy::new(true),
            Budgets::DEFAULT,
            connector,
        )
    }

    fn https_url(port: u16, host: &str, path: &str) -> TrackerUrl {
        TrackerUrl::parse(&format!("https://{host}:{port}{path}")).expect("tracker URL")
    }

    fn request(url: TrackerUrl) -> AnnounceRequest {
        announce_request(url, AnnounceEvent::None)
    }

    #[tokio::test]
    async fn announces_over_tls_and_verifies_the_dns_name() {
        let pki = TestPki::new();
        let (certificate, key) = pki.dns_leaf("localhost");
        let tracker = TlsTracker::start(vec![ok_response()], certificate, key).await;

        let response = test_client(&pki)
            .announce(request(https_url(
                tracker.address.port(),
                "localhost",
                "/announce",
            )))
            .await
            .expect("https announce");

        assert_eq!(response.interval, Duration::from_secs(1800));
        let (requests, alpn) = tracker.finish().await;
        assert_eq!(requests.len(), 1);
        assert_eq!(alpn.as_deref(), Some(&b"http/1.1"[..]));
        assert!(String::from_utf8_lossy(&requests[0]).starts_with("GET /announce?info_hash="));
    }

    #[tokio::test]
    async fn a_hostname_mismatch_fails_verification() {
        let pki = TestPki::new();
        let (certificate, key) = pki.dns_leaf("other.example");
        let tracker = TlsTracker::start(vec![ok_response()], certificate, key).await;

        assert_eq!(
            test_client(&pki)
                .announce(request(https_url(
                    tracker.address.port(),
                    "localhost",
                    "/announce",
                )))
                .await
                .unwrap_err(),
            TrackerError::Tls
        );
    }

    #[tokio::test]
    async fn an_expired_certificate_fails_verification() {
        let pki = TestPki::new();
        let (certificate, key) = pki.expired_leaf("localhost");
        let tracker = TlsTracker::start(vec![ok_response()], certificate, key).await;

        assert_eq!(
            test_client(&pki)
                .announce(request(https_url(
                    tracker.address.port(),
                    "localhost",
                    "/announce",
                )))
                .await
                .unwrap_err(),
            TrackerError::Tls
        );
    }

    #[tokio::test]
    async fn a_cn_only_certificate_fails_verification() {
        let pki = TestPki::new();
        let (certificate, key) = pki.cn_only_leaf("localhost");
        let tracker = TlsTracker::start(vec![ok_response()], certificate, key).await;

        assert_eq!(
            test_client(&pki)
                .announce(request(https_url(
                    tracker.address.port(),
                    "localhost",
                    "/announce",
                )))
                .await
                .unwrap_err(),
            TrackerError::Tls
        );
    }

    #[tokio::test]
    async fn an_unknown_ca_fails_verification() {
        let pki = TestPki::new();
        let (certificate, key) = pki.dns_leaf("localhost");
        let tracker = TlsTracker::start(vec![ok_response()], certificate, key).await;

        // Production connector: webpki roots only, no extra test root.
        let production = HttpTransport::new(resolver(), TargetPolicy::new(true));
        assert_eq!(
            production
                .announce(request(https_url(
                    tracker.address.port(),
                    "localhost",
                    "/announce",
                )))
                .await
                .unwrap_err(),
            TrackerError::Tls
        );
    }

    #[tokio::test]
    async fn an_ip_literal_with_a_matching_ip_san_succeeds() {
        let pki = TestPki::new();
        let (certificate, key) = pki.ip_leaf(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let tracker = TlsTracker::start(vec![ok_response()], certificate, key).await;

        let response = test_client(&pki)
            .announce(request(https_url(
                tracker.address.port(),
                "127.0.0.1",
                "/announce",
            )))
            .await
            .expect("IP SAN announce");
        assert_eq!(response.interval, Duration::from_secs(1800));
    }

    #[tokio::test]
    async fn an_ip_literal_without_an_ip_san_fails() {
        let pki = TestPki::new();
        let (certificate, key) = pki.dns_leaf("localhost");
        let tracker = TlsTracker::start(vec![ok_response()], certificate, key).await;

        assert_eq!(
            test_client(&pki)
                .announce(request(https_url(
                    tracker.address.port(),
                    "127.0.0.1",
                    "/announce",
                )))
                .await
                .unwrap_err(),
            TrackerError::Tls
        );
    }

    #[tokio::test]
    async fn a_plaintext_server_on_an_https_url_fails_closed() {
        let pki = TestPki::new();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind plaintext server");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buffer = [0u8; 4096];
            let _ = socket.read(&mut buffer).await;
            let _ = socket.write_all(&ok_response()).await;
            let _ = socket.shutdown().await;
        });

        assert_eq!(
            test_client(&pki)
                .announce(request(https_url(address.port(), "localhost", "/announce")))
                .await
                .unwrap_err(),
            TrackerError::Tls
        );
        server.await.expect("plaintext server");
    }

    #[tokio::test]
    async fn a_stalled_tls_handshake_times_out() {
        let pki = TestPki::new();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind silent server");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.expect("accept");
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let connector = tls::connector_with_extra_roots(&[pki.anchor()]).expect("connector");
        let transport = HttpTransport::with_tls(
            resolver(),
            TargetPolicy::new(true),
            Budgets {
                announce: Duration::from_secs(10),
                hop: Duration::from_secs(10),
                connect: Duration::from_secs(1),
                handshake: Duration::from_millis(50),
            },
            connector,
        );
        assert_eq!(
            transport
                .announce(request(https_url(address.port(), "localhost", "/announce")))
                .await
                .unwrap_err(),
            TrackerError::Timeout
        );
        server.abort();
    }

    #[tokio::test]
    async fn an_http_to_https_redirect_is_followed() {
        let pki = TestPki::new();
        let (certificate, key) = pki.dns_leaf("localhost");
        let tls_tracker = TlsTracker::start(vec![ok_response()], certificate, key).await;
        let location = format!("https://localhost:{}/next", tls_tracker.address.port());

        let plain = FakeTracker::start(vec![redirect(302, &location)]).await;
        let plain_url = TrackerUrl::parse(&format!(
            "http://localhost:{}/announce",
            plain.address.port()
        ))
        .expect("plain URL");
        let response = test_client(&pki)
            .announce(request(plain_url))
            .await
            .expect("upgraded announce");

        assert_eq!(response.interval, Duration::from_secs(1800));
        let plain_requests = plain.requests().await;
        assert_eq!(plain_requests.len(), 1);
        let (tls_requests, _) = tls_tracker.finish().await;
        assert_eq!(tls_requests.len(), 1);
        assert!(String::from_utf8_lossy(&tls_requests[0]).starts_with("GET /next?info_hash="));
    }
}
