//! HTTP response head parsing and framing selection.
//!
//! The parser is strict HTTP/1.x: `CRLF` line endings only, no obs-fold, and
//! exactly one `Location`. Header values are dropped except `Location`, which
//! is retained as raw bytes for the redirect stage and never formatted.
//! `Content-Length`, `Transfer-Encoding` and `Content-Encoding` are resolved
//! here so the body decoder receives one unambiguous framing.

#![allow(dead_code)] // The transport wires this in with the HTTP stage.

use std::fmt;

use crate::tracker::{MAX_RESPONSE_BYTES, TrackerError};

/// Maximum accepted response head length in bytes, including the final empty
/// line.
pub const MAX_HEAD_BYTES: usize = 64 * 1024;

/// Maximum accepted header lines, excluding the status line.
pub const MAX_HEADER_LINES: usize = 100;

/// Maximum accepted length of one line, excluding its `CRLF`.
pub const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;

/// Maximum accepted raw `Location` length in bytes.
pub const MAX_LOCATION_BYTES: usize = 2048;

/// How the response body is delimited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framing {
    /// Exactly this many bytes follow the head.
    Length(usize),
    /// A `Transfer-Encoding: chunked` body.
    Chunked,
    /// The body ends when the connection closes.
    Close,
}

/// What the transport does with the status code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusClass {
    /// 200: the body is an announce response.
    Success,
    /// 301, 302, 303, 307 or 308: follow `Location`.
    Redirect,
    /// Every other status: a terminal [`TrackerError::HttpStatus`].
    Terminal,
}

/// A parsed response head.
#[derive(PartialEq, Eq)]
pub struct Head {
    /// Numeric status code.
    pub status: u16,
    /// What the transport does with the status.
    pub class: StatusClass,
    /// Body framing.
    pub framing: Framing,
    /// Raw `Location` value, if any. Never formatted.
    pub location: Option<Vec<u8>>,
}

impl fmt::Debug for Head {
    /// Prints the status, class and framing, and only the location length.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Head")
            .field("status", &self.status)
            .field("class", &self.class)
            .field("framing", &self.framing)
            .field("location", &self.location.as_ref().map(Vec::len))
            .finish()
    }
}

/// Parses a response head from the start of `bytes`.
///
/// Returns the head and the number of bytes it occupies, including the final
/// empty line. Bytes after that offset are the body. A missing terminator is
/// [`TrackerError::MalformedResponse`]; callers that read incrementally treat
/// a short buffer as "need more" and call again.
///
/// The status line must name HTTP/1.0 or HTTP/1.1 and carry three status
/// digits. The parser accepts an empty reason phrase (`HTTP/1.1 200 `) but
/// not a missing separator.
pub fn parse(bytes: &[u8]) -> Result<(Head, usize), TrackerError> {
    let Some(offset) = find_terminator(bytes) else {
        return Err(if bytes.len() > MAX_HEAD_BYTES {
            TrackerError::TooLarge
        } else {
            TrackerError::MalformedResponse
        });
    };
    let consumed = offset + 4;
    if consumed > MAX_HEAD_BYTES {
        return Err(TrackerError::TooLarge);
    }

    let lines = split_lines(bytes.get(..offset).unwrap_or_default());
    if lines.len().saturating_sub(1) > MAX_HEADER_LINES {
        return Err(TrackerError::MalformedResponse);
    }
    for line in &lines {
        if line.len() > MAX_HEADER_LINE_BYTES || line.iter().any(|byte| is_forbidden(*byte)) {
            return Err(TrackerError::MalformedResponse);
        }
    }

    let (status, class) = parse_status_line(lines.first().copied().unwrap_or_default())?;

    let mut content_length: Option<usize> = None;
    let mut content_length_raw: Option<&[u8]> = None;
    let mut chunked = false;
    let mut location: Option<Vec<u8>> = None;

    for line in lines.iter().skip(1) {
        let (name, value) = parse_header_line(line)?;
        if name.eq_ignore_ascii_case(b"content-length") {
            let length = parse_content_length(value)?;
            if let Some(raw) = content_length_raw
                && raw != value
            {
                return Err(TrackerError::MalformedResponse);
            }
            content_length_raw = Some(value);
            content_length = Some(length);
        } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
            if chunked || !value.eq_ignore_ascii_case(b"chunked") {
                return Err(TrackerError::MalformedResponse);
            }
            chunked = true;
        } else if name.eq_ignore_ascii_case(b"content-encoding") {
            if !value.eq_ignore_ascii_case(b"identity") {
                return Err(TrackerError::MalformedResponse);
            }
        } else if name.eq_ignore_ascii_case(b"location") {
            if location.is_some() || value.len() > MAX_LOCATION_BYTES {
                return Err(TrackerError::MalformedResponse);
            }
            location = Some(value.to_vec());
        }
    }

    if chunked && content_length.is_some() {
        return Err(TrackerError::MalformedResponse);
    }
    if class == StatusClass::Redirect && location.is_none() {
        return Err(TrackerError::MalformedResponse);
    }

    let framing = if chunked {
        Framing::Chunked
    } else if let Some(length) = content_length {
        Framing::Length(length)
    } else {
        Framing::Close
    };

    Ok((
        Head {
            status,
            class,
            framing,
            location,
        },
        consumed,
    ))
}

/// Returns the offset of the first `CRLF CRLF`.
pub(crate) fn find_terminator(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

/// Splits the head on `CRLF`, keeping any lone CR or LF inside a line.
fn split_lines(head: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut rest = head;
    loop {
        match rest.windows(2).position(|window| window == b"\r\n") {
            Some(index) => {
                lines.push(rest.get(..index).unwrap_or_default());
                rest = rest.get(index + 2..).unwrap_or_default();
            }
            None => {
                lines.push(rest);
                return lines;
            }
        }
    }
}

/// Returns whether a byte may not appear in a status line or header line.
fn is_forbidden(byte: u8) -> bool {
    matches!(byte, 0 | b'\r' | b'\n')
}

/// Parses the status line and classifies its code.
fn parse_status_line(line: &[u8]) -> Result<(u16, StatusClass), TrackerError> {
    let (version, rest) = split_once_byte(line, b' ').ok_or(TrackerError::MalformedResponse)?;
    if version != b"HTTP/1.1" && version != b"HTTP/1.0" {
        return Err(TrackerError::MalformedResponse);
    }

    let code = rest.get(..3).ok_or(TrackerError::MalformedResponse)?;
    if !code.iter().all(u8::is_ascii_digit) {
        return Err(TrackerError::MalformedResponse);
    }
    let status = u16::from(code.first().copied().unwrap_or(b'0') - b'0') * 100
        + u16::from(code.get(1).copied().unwrap_or(b'0') - b'0') * 10
        + u16::from(code.get(2).copied().unwrap_or(b'0') - b'0');
    if !(100..=999).contains(&status) {
        return Err(TrackerError::MalformedResponse);
    }
    match rest.get(3..) {
        Some(reason) if reason.first() == Some(&b' ') => {}
        _ => return Err(TrackerError::MalformedResponse),
    }

    let class = match status {
        200 => StatusClass::Success,
        301 | 302 | 303 | 307 | 308 => StatusClass::Redirect,
        _ => StatusClass::Terminal,
    };
    Ok((status, class))
}

/// Splits one `name: value` line.
///
/// The name must be a non-empty RFC token with no whitespace before the
/// colon. Leading and trailing spaces and tabs are removed from the value;
/// the rest is kept raw.
fn parse_header_line(line: &[u8]) -> Result<(&[u8], &[u8]), TrackerError> {
    if matches!(line.first(), Some(b' ' | b'\t')) {
        return Err(TrackerError::MalformedResponse);
    }
    let (name, value) = split_once_byte(line, b':').ok_or(TrackerError::MalformedResponse)?;
    if name.is_empty() || !name.iter().all(|byte| is_token(*byte)) {
        return Err(TrackerError::MalformedResponse);
    }
    Ok((name, trim_ows(value)))
}

/// Returns whether a byte is an RFC 9110 token character.
fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Removes leading and trailing spaces and tabs only.
fn trim_ows(mut value: &[u8]) -> &[u8] {
    while matches!(value.first(), Some(b' ' | b'\t')) {
        value = value.get(1..).unwrap_or_default();
    }
    while matches!(value.last(), Some(b' ' | b'\t')) {
        value = value
            .get(..value.len().saturating_sub(1))
            .unwrap_or_default();
    }
    value
}

/// Parses a `Content-Length` value.
fn parse_content_length(value: &[u8]) -> Result<usize, TrackerError> {
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return Err(TrackerError::MalformedResponse);
    }
    let mut length = 0usize;
    for digit in value {
        length = length
            .checked_mul(10)
            .and_then(|length| length.checked_add(usize::from(digit - b'0')))
            .ok_or(TrackerError::TooLarge)?;
    }
    if length > MAX_RESPONSE_BYTES {
        return Err(TrackerError::TooLarge);
    }
    Ok(length)
}

/// Splits a byte slice at the first occurrence of `needle`.
fn split_once_byte(haystack: &[u8], needle: u8) -> Option<(&[u8], &[u8])> {
    let index = haystack.iter().position(|byte| *byte == needle)?;
    let left = haystack.get(..index)?;
    let right = haystack.get(index + 1..)?;
    Some((left, right))
}

#[cfg(test)]
mod tests;
