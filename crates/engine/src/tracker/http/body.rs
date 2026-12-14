//! Incremental HTTP response body decoding.
//!
//! One [`BodyDecoder`] is fed the bytes after the response head and reports
//! when the body is complete. Three framings from [`super::head::Framing`]
//! are supported: an exact `Content-Length`, `Transfer-Encoding: chunked`,
//! and a close-delimited body that completes on a clean EOF.
//!
//! The decoder never buffers more than the response cap. Chunk sizes are
//! hex and their extensions are ignored, but the size line is capped and an
//! extension that is not separated by `;` or contains control bytes is
//! malformed. Trailers are discarded and only their total size is capped.

#![allow(dead_code)] // The transport wires this in with the HTTP stage.

use crate::tracker::{MAX_RESPONSE_BYTES, TrackerError};

use super::head::Framing;
use super::request::hex_value;

/// Maximum accepted chunk-size line content length, excluding `CRLF`.
pub const MAX_CHUNK_SIZE_LINE_BYTES: usize = 1024;

/// Maximum accepted trailer-section length in bytes, including `CRLF`s.
pub const MAX_TRAILER_BYTES: usize = 8 * 1024;

/// Maximum number of body bytes reserved up front from a declared length.
const INITIAL_BODY_CAPACITY: usize = 64 * 1024;

/// Where the decoder is in the body.
#[derive(Clone, Copy)]
enum State {
    /// Bytes remain until the declared length is reached.
    Fixed { remaining: usize },
    /// The body ends when the connection closes.
    Close,
    /// Reading the next chunk-size line.
    ChunkSize,
    /// Reading chunk data.
    Data { remaining: usize },
    /// The chunk data ended; exactly `CRLF` must follow.
    DataCrlf,
    /// Reading and discarding the trailer section.
    Trailer,
    /// The body is complete.
    Complete,
    /// A framing error ended the body.
    Failed,
}

/// Decodes one response body from the bytes after the head.
pub struct BodyDecoder {
    state: State,
    body: Vec<u8>,
    line: Vec<u8>,
    trailer_bytes: usize,
    failed: Option<TrackerError>,
}

impl std::fmt::Debug for BodyDecoder {
    /// Prints only lengths; body bytes are never formatted.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BodyDecoder")
            .field("complete", &self.is_complete())
            .field("body_len", &self.body.len())
            .finish()
    }
}

impl BodyDecoder {
    /// Creates a decoder for one framing.
    ///
    /// A `Content-Length` above [`MAX_RESPONSE_BYTES`] is
    /// [`TrackerError::TooLarge`] before any byte is read.
    pub fn new(framing: Framing) -> Result<Self, TrackerError> {
        let state = match framing {
            Framing::Length(0) => State::Complete,
            Framing::Length(length) => {
                if length > MAX_RESPONSE_BYTES {
                    return Err(TrackerError::TooLarge);
                }
                State::Fixed { remaining: length }
            }
            Framing::Chunked => State::ChunkSize,
            Framing::Close => State::Close,
        };
        let capacity = match framing {
            Framing::Length(length) => length.min(INITIAL_BODY_CAPACITY),
            Framing::Chunked | Framing::Close => 0,
        };
        Ok(Self {
            state,
            body: Vec::with_capacity(capacity),
            line: Vec::new(),
            trailer_bytes: 0,
            failed: None,
        })
    }

    /// Feeds the next body bytes.
    ///
    /// Bytes after a complete fixed-length body are ignored. Once the
    /// decoder has failed, every later call returns the same error.
    pub fn push(&mut self, data: &[u8]) -> Result<(), TrackerError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }

        let mut index = 0;
        while index < data.len() {
            match self.state {
                State::Complete => return Ok(()),
                State::Failed => {
                    return Err(self
                        .failed
                        .clone()
                        .unwrap_or(TrackerError::MalformedResponse));
                }
                State::Close => {
                    let available = data.get(index..).unwrap_or_default();
                    if self.body.len() + available.len() > MAX_RESPONSE_BYTES {
                        return self.fail(TrackerError::TooLarge);
                    }
                    self.body.extend_from_slice(available);
                    index = data.len();
                }
                State::Fixed { remaining } => {
                    let take = remaining.min(data.len().saturating_sub(index));
                    let next = data.get(index..index + take).unwrap_or_default();
                    if self.body.len() + take > MAX_RESPONSE_BYTES {
                        return self.fail(TrackerError::TooLarge);
                    }
                    self.body.extend_from_slice(next);
                    index += take;
                    self.state = if take == remaining {
                        State::Complete
                    } else {
                        State::Fixed {
                            remaining: remaining - take,
                        }
                    };
                }
                State::ChunkSize => {
                    let available = data.get(index..).unwrap_or_default();
                    let consumed = self.consume_chunk_size(available)?;
                    index += consumed;
                    if !self.line.ends_with(b"\r\n") {
                        return Ok(());
                    }
                    let line = std::mem::take(&mut self.line);
                    self.apply_chunk_size(&line)?;
                }
                State::Data { remaining } => {
                    let take = remaining.min(data.len().saturating_sub(index));
                    let next = data.get(index..index + take).unwrap_or_default();
                    if self.body.len() + take > MAX_RESPONSE_BYTES {
                        return self.fail(TrackerError::TooLarge);
                    }
                    self.body.extend_from_slice(next);
                    index += take;
                    self.state = if take == remaining {
                        State::DataCrlf
                    } else {
                        State::Data {
                            remaining: remaining - take,
                        }
                    };
                }
                State::DataCrlf => {
                    while index < data.len() && self.line.len() < 2 {
                        self.line.push(data[index]);
                        index += 1;
                    }
                    if self.line.len() == 2 {
                        if self.line != b"\r\n" {
                            return self.fail(TrackerError::MalformedResponse);
                        }
                        self.line.clear();
                        self.state = State::ChunkSize;
                    }
                }
                State::Trailer => {
                    while index < data.len() {
                        self.trailer_bytes += 1;
                        if self.trailer_bytes > MAX_TRAILER_BYTES {
                            return self.fail(TrackerError::MalformedResponse);
                        }
                        self.line.push(data[index]);
                        index += 1;
                        if self.line.ends_with(b"\r\n") {
                            let empty = self.line.len() == 2;
                            self.line.clear();
                            if empty {
                                self.state = State::Complete;
                                break;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Signals a clean EOF from the peer.
    ///
    /// Only a close-delimited body or an already complete body succeeds; a
    /// truncated fixed-length or chunked body is
    /// [`TrackerError::MalformedResponse`]. A timeout or reset is not an EOF
    /// and must be reported by the caller without calling this method.
    pub fn finish(&mut self) -> Result<(), TrackerError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        match self.state {
            State::Complete => Ok(()),
            State::Close => {
                self.state = State::Complete;
                Ok(())
            }
            _ => self.fail(TrackerError::MalformedResponse),
        }
    }

    /// Returns whether the body is complete.
    pub fn is_complete(&self) -> bool {
        matches!(self.state, State::Complete)
    }

    /// Returns the decoded body.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Consumes the decoder and returns the decoded body.
    pub fn into_body(self) -> Vec<u8> {
        self.body
    }

    /// Records a failure and returns it.
    fn fail<T>(&mut self, error: TrackerError) -> Result<T, TrackerError> {
        self.state = State::Failed;
        self.failed = Some(error.clone());
        Err(error)
    }

    /// Consumes bytes into the chunk-size line buffer.
    ///
    /// Returns the number of bytes consumed. `self.line` ends with `CRLF` only
    /// when a complete line was read; the caller then applies it.
    fn consume_chunk_size(&mut self, data: &[u8]) -> Result<usize, TrackerError> {
        let limit = MAX_CHUNK_SIZE_LINE_BYTES + 2;
        let mut consumed = 0;
        while consumed < data.len() {
            self.line.push(data[consumed]);
            consumed += 1;
            if self.line.ends_with(b"\r\n") {
                break;
            }
            if self.line.len() >= limit {
                return self.fail(TrackerError::MalformedResponse);
            }
        }
        Ok(consumed)
    }

    /// Applies one complete chunk-size line, including its `CRLF`.
    fn apply_chunk_size(&mut self, line: &[u8]) -> Result<(), TrackerError> {
        let content = line.get(..line.len().saturating_sub(2)).unwrap_or_default();
        let digits = content
            .iter()
            .position(|byte| !byte.is_ascii_hexdigit())
            .unwrap_or(content.len());
        if digits == 0 {
            return self.fail(TrackerError::MalformedResponse);
        }

        let mut size = 0usize;
        for byte in &content[..digits] {
            let Some(digit) = hex_value(*byte) else {
                return self.fail(TrackerError::MalformedResponse);
            };
            let Some(grown) = size
                .checked_mul(16)
                .and_then(|size| size.checked_add(usize::from(digit)))
            else {
                return self.fail(TrackerError::TooLarge);
            };
            size = grown;
        }

        let extension = trim_ows(&content[digits..]);
        if !extension.is_empty()
            && (!extension.starts_with(b";")
                || extension.iter().any(|byte| *byte < b' ' || *byte == 0x7F))
        {
            return self.fail(TrackerError::MalformedResponse);
        }

        self.state = if size == 0 {
            State::Trailer
        } else if size > MAX_RESPONSE_BYTES {
            return self.fail(TrackerError::TooLarge);
        } else {
            State::Data { remaining: size }
        };
        Ok(())
    }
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

#[cfg(test)]
mod tests;
