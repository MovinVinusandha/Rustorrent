//! HTTP/HTTPS announce transport.
//!
//! One `GET` per hop, `Connection: close`, no keep-alive and no body. Every
//! hop resolves, connects, sends and reads from scratch; a redirect target is
//! parsed and policy-checked before the next connection. The whole announce
//! is capped at 60 seconds (2 seconds for `stopped`), each hop at 30 seconds,
//! a TCP connect at 10 seconds and a TLS handshake at 10 seconds.
//!
//! An `https` URL is always parsed. With the `https` feature the hop wraps the
//! socket in a rustls stream before the request is written. Without it the URL
//! is rejected with [`TrackerError::UnsupportedScheme`] after resolution and
//! before any socket is created, so a plaintext request never reaches a TLS
//! port.

#![allow(dead_code)] // The session wires the transport in item 10; tests drive it today.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
#[cfg(feature = "https")]
use std::sync::OnceLock;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::body::BodyDecoder;
use super::head::{self, Framing, Head, MAX_HEAD_BYTES, StatusClass};
use super::redirect;
use super::request;
#[cfg(feature = "https")]
use super::tls;
use crate::tracker::{
    AnnounceEvent, AnnounceRequest, AnnounceResponse, Resolver, Scheme, TargetPolicy, TrackerError,
    TrackerTransport, decode_response,
};

/// Budget for one whole announce, including every redirect.
pub(crate) const ANNOUNCE_BUDGET: Duration = Duration::from_secs(60);

/// Budget for one hop: DNS, connect, TLS, request and response.
pub(crate) const HOP_BUDGET: Duration = Duration::from_secs(30);

/// Budget for one TCP connect.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Budget for one TLS handshake, inside the hop budget.
pub(crate) const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Budget for a `stopped` announce.
pub(crate) const STOPPED_BUDGET: Duration = Duration::from_secs(2);

/// Maximum number of redirects followed before the announce fails.
pub(crate) const MAX_REDIRECTS: usize = 5;

/// Sends HTTP announces for one tracker URL.
pub(crate) struct HttpTransport {
    resolver: Arc<dyn Resolver>,
    policy: TargetPolicy,
    budgets: Budgets,
    /// Built once on the first `https` hop; `None` when the build failed.
    #[cfg(feature = "https")]
    tls: OnceLock<Option<tokio_rustls::TlsConnector>>,
}

impl HttpTransport {
    /// Builds a transport with the given resolver and target policy.
    pub(crate) fn new(resolver: Arc<dyn Resolver>, policy: TargetPolicy) -> Self {
        Self {
            resolver,
            policy,
            budgets: Budgets::DEFAULT,
            #[cfg(feature = "https")]
            tls: OnceLock::new(),
        }
    }

    /// Builds a transport with test budgets.
    #[cfg(test)]
    fn with_budgets(resolver: Arc<dyn Resolver>, policy: TargetPolicy, budgets: Budgets) -> Self {
        Self {
            resolver,
            policy,
            budgets,
            #[cfg(feature = "https")]
            tls: OnceLock::new(),
        }
    }

    /// Builds a transport that trusts an extra test root.
    #[cfg(all(test, feature = "https"))]
    fn with_tls(
        resolver: Arc<dyn Resolver>,
        policy: TargetPolicy,
        budgets: Budgets,
        connector: tokio_rustls::TlsConnector,
    ) -> Self {
        let tls = OnceLock::new();
        let _ = tls.set(Some(connector));
        Self {
            resolver,
            policy,
            budgets,
            tls,
        }
    }

    /// Runs one announce and follows its redirects.
    async fn run(&self, request: AnnounceRequest) -> Result<AnnounceResponse, TrackerError> {
        if !matches!(request.url.scheme(), Scheme::Http | Scheme::Https) {
            return Err(TrackerError::UnsupportedScheme);
        }
        let budget = self.budgets.announce(request.event);
        timeout(budget, self.follow(request))
            .await
            .map_err(|_| TrackerError::Timeout)?
    }

    /// Follows redirects until a successful response or a terminal one.
    async fn follow(&self, request: AnnounceRequest) -> Result<AnnounceResponse, TrackerError> {
        let mut url = request.url.clone();
        let mut redirects = 0;
        loop {
            let mut current = request.clone();
            current.url = url;
            let hop = timeout(self.budgets.hop, self.hop(&current))
                .await
                .map_err(|_| TrackerError::Timeout)?;
            match hop? {
                Hop::Announce(response) => return Ok(response),
                Hop::Status(status) => return Err(TrackerError::HttpStatus(status)),
                Hop::Redirect(location) => {
                    if redirects == MAX_REDIRECTS {
                        return Err(TrackerError::Redirect);
                    }
                    redirects += 1;
                    url = redirect::resolve(&current.url, &location, request.redirect)?;
                }
            }
        }
    }

    /// Resolves, connects and performs one request/response exchange.
    async fn hop(&self, request: &AnnounceRequest) -> Result<Hop, TrackerError> {
        let url = &request.url;
        let address = self
            .resolver
            .resolve(url.host(), url.port(), self.policy)
            .await?;

        // Without the feature an `https` URL stops after resolution and
        // before any socket exists.
        #[cfg(not(feature = "https"))]
        if url.scheme() == Scheme::Https {
            return Err(TrackerError::UnsupportedScheme);
        }

        let mut stream = timeout(self.budgets.connect, TcpStream::connect(address))
            .await
            .map_err(|_| TrackerError::Timeout)?
            .map_err(map_io_error)?;

        #[cfg(feature = "https")]
        if url.scheme() == Scheme::Https {
            let connector = self.tls_connector()?;
            let mut stream =
                tls::handshake(connector, url.host(), stream, self.budgets.handshake).await?;
            return self.exchange(&mut stream, request).await;
        }

        self.exchange(&mut stream, request).await
    }

    /// Returns the cached TLS connector, building it on first use.
    #[cfg(feature = "https")]
    fn tls_connector(&self) -> Result<&tokio_rustls::TlsConnector, TrackerError> {
        self.tls
            .get_or_init(|| tls::connector().ok())
            .as_ref()
            .ok_or(TrackerError::Tls)
    }

    /// Writes one request and reads its response.
    async fn exchange<S>(
        &self,
        stream: &mut S,
        request: &AnnounceRequest,
    ) -> Result<Hop, TrackerError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        stream
            .write_all(&request::encode(request))
            .await
            .map_err(map_io_error)?;

        let (head, buffer, consumed) = read_head(stream).await?;
        match head.class {
            StatusClass::Terminal => Ok(Hop::Status(head.status)),
            StatusClass::Redirect => head
                .location
                .map(Hop::Redirect)
                .ok_or(TrackerError::MalformedResponse),
            StatusClass::Success => {
                let body = read_body(
                    stream,
                    head.framing,
                    buffer.get(consumed..).unwrap_or_default(),
                )
                .await?;
                Ok(Hop::Announce(decode_response(&body)?))
            }
        }
    }
}

impl TrackerTransport for HttpTransport {
    fn announce<'a>(
        &'a self,
        request: AnnounceRequest,
    ) -> Pin<Box<dyn Future<Output = Result<AnnounceResponse, TrackerError>> + Send + 'a>> {
        Box::pin(self.run(request))
    }

    fn max_duration(&self, event: AnnounceEvent) -> Duration {
        self.budgets.announce(event)
    }
}

/// Transport budgets, overridable in tests.
#[derive(Clone, Copy)]
struct Budgets {
    announce: Duration,
    hop: Duration,
    connect: Duration,
    handshake: Duration,
}

impl Budgets {
    /// Production budgets from the ADR table.
    const DEFAULT: Self = Self {
        announce: ANNOUNCE_BUDGET,
        hop: HOP_BUDGET,
        connect: CONNECT_TIMEOUT,
        handshake: TLS_HANDSHAKE_TIMEOUT,
    };

    /// Returns the whole-announce budget for one event.
    fn announce(self, event: AnnounceEvent) -> Duration {
        if event.is_stopped() {
            STOPPED_BUDGET.min(self.announce)
        } else {
            self.announce
        }
    }
}

/// Result of one request/response exchange.
enum Hop {
    /// A decoded announce response.
    Announce(AnnounceResponse),
    /// A status the transport does not follow.
    Status(u16),
    /// A redirect target, still raw.
    Redirect(Vec<u8>),
}

/// Reads and parses the response head, keeping the bytes already read.
async fn read_head<S>(stream: &mut S) -> Result<(Head, Vec<u8>, usize), TrackerError>
where
    S: AsyncRead + Unpin,
{
    let mut buffer = Vec::with_capacity(2048);
    let mut chunk = [0u8; 8192];
    loop {
        if head::find_terminator(&buffer).is_some() {
            let (head, consumed) = head::parse(&buffer)?;
            return Ok((head, buffer, consumed));
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Err(TrackerError::TooLarge);
        }
        let read = stream.read(&mut chunk).await.map_err(map_io_error)?;
        if read == 0 {
            return Err(TrackerError::MalformedResponse);
        }
        buffer.extend_from_slice(chunk.get(..read).unwrap_or_default());
    }
}

/// Reads the body under its framing and returns the raw bytes.
async fn read_body<S>(
    stream: &mut S,
    framing: Framing,
    initial: &[u8],
) -> Result<Vec<u8>, TrackerError>
where
    S: AsyncRead + Unpin,
{
    let mut decoder = BodyDecoder::new(framing)?;
    decoder.push(initial)?;
    let mut chunk = [0u8; 16 * 1024];
    while !decoder.is_complete() {
        let read = stream.read(&mut chunk).await.map_err(map_io_error)?;
        if read == 0 {
            decoder.finish()?;
            break;
        }
        decoder.push(chunk.get(..read).unwrap_or_default())?;
    }
    Ok(decoder.into_body())
}

/// Maps a socket error to a tracker error.
///
/// A refused connection or a reset ends the attempt immediately, matching the
/// UDP transport: waiting for the deadline would only delay failover.
fn map_io_error(error: io::Error) -> TrackerError {
    match error.kind() {
        io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset => TrackerError::Connect,
        kind => TrackerError::Io { kind },
    }
}

#[cfg(test)]
mod tests;
