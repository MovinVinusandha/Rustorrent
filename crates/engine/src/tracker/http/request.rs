//! HTTP/1.1 announce request builder.
//!
//! The request is rebuilt from the parsed URL, never concatenated onto the
//! original string: the path and the retained query are taken from
//! [`TrackerUrl`], and an existing announce parameter is removed before every
//! value is re-added. Byte parameters are percent-encoded by hand, so a
//! passkey-shaped original spelling cannot survive and our values always win.

#![allow(dead_code)] // The transport wires this in with the HTTP stage.

use crate::tracker::{AnnounceRequest, TrackerUrl};

use super::USER_AGENT;

/// Query parameters this builder owns.
///
/// Every original spelling is removed first, so a tracker URL cannot supply
/// its own announce values. The names are compared after percent-decoding and
/// case-insensitively.
const REPLACED_PARAMETERS: [&[u8]; 14] = [
    b"info_hash",
    b"peer_id",
    b"port",
    b"uploaded",
    b"downloaded",
    b"left",
    b"compact",
    b"event",
    b"numwant",
    b"key",
    b"trackerid",
    b"ip",
    b"ipv4",
    b"ipv6",
];

/// Builds the complete request head for one announce.
///
/// The result is ASCII and ends with the empty line that terminates the
/// request head. There is no body: the announce is a `GET`.
pub(crate) fn encode(announce: &AnnounceRequest) -> Vec<u8> {
    let mut request = String::with_capacity(512);
    request.push_str("GET ");
    push_target(&mut request, announce);
    request.push_str(" HTTP/1.1\r\nHost: ");
    push_host(&mut request, &announce.url);
    request.push_str("\r\nUser-Agent: ");
    request.push_str(USER_AGENT);
    request.push_str("\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n");
    request.into_bytes()
}

/// Appends the request target: path, retained query, then announce values.
fn push_target(output: &mut String, announce: &AnnounceRequest) {
    let url = &announce.url;
    output.push_str(url.path());

    let mut started = false;
    if let Some(query) = url.query() {
        for part in query.split('&') {
            // An empty segment (including the one after a bare `?`) would
            // otherwise become `?&` before the first announce value.
            if part.is_empty() || is_replaced(part) {
                continue;
            }
            push_separator(output, &mut started);
            output.push_str(part);
        }
    }

    push_separator(output, &mut started);
    output.push_str("info_hash=");
    push_encoded(output, announce.info_hash.as_bytes());

    push_separator(output, &mut started);
    output.push_str("peer_id=");
    push_encoded(output, &announce.peer_id);

    push_decimal(output, &mut started, "port", u64::from(announce.port));
    push_decimal(output, &mut started, "uploaded", announce.stats.uploaded);
    push_decimal(
        output,
        &mut started,
        "downloaded",
        announce.stats.downloaded,
    );
    push_decimal(output, &mut started, "left", announce.stats.left);

    push_separator(output, &mut started);
    output.push_str("compact=1");

    if let Some(event) = announce.event.as_http() {
        push_separator(output, &mut started);
        output.push_str("event=");
        output.push_str(event);
    }

    push_separator(output, &mut started);
    output.push_str("numwant=");
    output.push_str(&announce.num_want.to_string());

    push_decimal(output, &mut started, "key", u64::from(announce.key));

    if let Some(tracker_id) = &announce.tracker_id {
        push_separator(output, &mut started);
        output.push_str("trackerid=");
        push_encoded(output, tracker_id.as_bytes());
    }
}

/// Starts the query with `?` or extends it with `&`.
fn push_separator(output: &mut String, started: &mut bool) {
    output.push(if *started { '&' } else { '?' });
    *started = true;
}

/// Appends `name=value` with a decimal value.
fn push_decimal(output: &mut String, started: &mut bool, name: &str, value: u64) {
    push_separator(output, started);
    output.push_str(name);
    output.push('=');
    output.push_str(&value.to_string());
}

/// Appends the `Host` header value.
///
/// The default port for the scheme is omitted; an IPv6 literal keeps its
/// brackets. `TrackerUrl` already normalized the host, so nothing else is
/// changed here.
fn push_host(output: &mut String, url: &TrackerUrl) {
    output.push_str(&url.host().to_string());
    if url.scheme().default_port() != Some(url.port()) {
        output.push(':');
        output.push_str(&url.port().to_string());
    }
}

/// Returns whether the query segment is an announce parameter we replace.
fn is_replaced(part: &str) -> bool {
    let name = part.split_once('=').map_or(part, |(name, _)| name);
    // The URL parser already validated every percent sequence. A name that
    // still cannot be decoded is not one of ours, so it is kept.
    let Some(decoded) = percent_decode(name) else {
        return false;
    };
    REPLACED_PARAMETERS
        .iter()
        .any(|reserved| decoded.eq_ignore_ascii_case(reserved))
}

/// Decodes `%XX` sequences in a query name.
fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    Some(decoded)
}

/// Returns the value of one uppercase or lowercase hex digit.
pub(crate) fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Percent-encodes bytes with uppercase hex.
///
/// Only the unreserved set `A-Z a-z 0-9 - . _ ~` is kept literally; a space
/// becomes `%20`, never `+`, and a literal `+` or `%` is escaped.
fn push_encoded(output: &mut String, bytes: &[u8]) {
    const HEX: [u8; 16] = *b"0123456789ABCDEF";
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            output.push(char::from(byte));
        } else {
            output.push('%');
            output.push(char::from(HEX[usize::from(byte >> 4)]));
            output.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
}

#[cfg(test)]
mod tests;
