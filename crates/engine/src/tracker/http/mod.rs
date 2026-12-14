//! HTTP/HTTPS tracker transport.
//!
//! [`request`] builds the one `GET` an announce sends. The response head,
//! body framing and the connection itself land in the following commits:
//! this module grows one pure, testable stage at a time.
//!
//! Time and network I/O never live in the pure stages, so they can be tested
//! from vectors and fuzzed without a socket.

pub(crate) mod request;

/// `User-Agent` sent with every HTTP announce.
pub(crate) const USER_AGENT: &str = "bt-app/0.1";
