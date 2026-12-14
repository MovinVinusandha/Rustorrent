//! HTTP/HTTPS tracker transport.
//!
//! [`request`] builds the one `GET` an announce sends. The response head,
//! body framing and the connection itself land in the following commits:
//! this module grows one pure, testable stage at a time.
//!
//! Time and network I/O never live in the pure stages, so they can be tested
//! from vectors and fuzzed without a socket.

pub(crate) mod request;

/// Parses untrusted response bytes, exposed to the `tracker_http_head` and
/// `tracker_http_body` fuzz targets.
#[cfg(feature = "fuzzing")]
pub mod body;
#[cfg(not(feature = "fuzzing"))]
pub(crate) mod body;
#[cfg(feature = "fuzzing")]
pub mod head;
#[cfg(not(feature = "fuzzing"))]
pub(crate) mod head;
pub(crate) mod redirect;
#[cfg(feature = "https")]
pub(crate) mod tls;
pub(crate) mod transport;

/// `User-Agent` sent with every HTTP announce.
pub(crate) const USER_AGENT: &str = "bt-app/0.1";
