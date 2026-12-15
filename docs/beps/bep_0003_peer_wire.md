# BEP 3: Peer wire protocol - field notes

Status: planned for v0.1 (roadmap item 5).
Source: https://www.bittorrent.org/beps/bep_0003.html
Reviewed: 2026-12-15

This is a working summary in our own words, not a copy of the BEP. Each
statement is labelled "BEP says" (checked against the BEP 3 text) or
"Our decision" (an implementation choice that the BEP does not require).
`bep_0003.md` covers bencode and metainfo, `bep_0003_tracker.md` covers the
HTTP tracker fields, and this note covers the peer connection: the handshake
and the length-prefixed message stream.

## Scope

- BEP says: the peer protocol runs over TCP or uTP and is symmetrical.
  Messages look the same in both directions.
- BEP says: each connection keeps two bits of state per direction, choked
  and interested, and both start out choked and not interested.
- BEP says: data transfer happens when one side is interested and the other
  side is not choking it. Interest state must be kept up to date at all
  times.
- Our decision: v0.1 implements TCP only; uTP is out of scope.
- Our decision: item 5 covers the handshake and the message layer, as pure
  codecs. Sockets, timeouts, keep-alive scheduling, and the peer state
  machine are a later slice, and piece selection and choking policy are
  items 6 and 7.
- Our decision: the codecs never allocate a buffer from a length read off
  the wire before that length has been checked against a fixed cap.

## Handshake

- BEP says: the handshake is 68 bytes: one length byte, the 19-byte string
  `BitTorrent protocol`, eight reserved bytes, the 20-byte info-hash, and the
  20-byte peer ID.
- BEP says: the leading length byte exists so that a new protocol can be
  distinguished trivially from this one.
- BEP says: all later integers in the protocol are four bytes big-endian.
- BEP says: the reserved bytes are zero in all current implementations, and
  using them for extensions needs coordination.
- BEP says: if both sides do not send the same info-hash they sever the
  connection. The one exception is a downloader serving several torrents on
  one port: it may wait for the incoming hash and answer with the same one if
  it is in its list.
- BEP says: after the hash comes the peer ID that the peer reports to
  trackers. If the receiving side's peer ID does not match the one the
  initiating side expects, it severs the connection.
- Our decision: the length byte and the protocol string are compared exactly.
  Any other length or string is rejected; there is no super-protocol
  negotiation.
- Our decision: the reserved field is preserved byte for byte and never
  rejected for nonzero bits, so extension bits survive. Item 5 does not
  interpret any bit; BEP 10 reserves `reserved[5] & 0x10`.
- Our decision: info-hash and peer ID are opaque 20-byte values. There is no
  UTF-8 check, no printable-ASCII check, and no client-prefix check.
- Our decision: decoding accepts exactly 68 bytes: shorter sharing is
  incomplete rather than malformed, and the connection task owns that
  distinction.
- Our decision: `decode_for` takes the expected info-hash and returns a typed
  `InfoHashMismatch` so a caller cannot forget the comparison. Inbound
  connections adopt the hash they receive and compare it against the torrent
  table themselves.
- Our decision: the two-minute keep-alive guidance and handshake timeouts
  belong to the connection task, not to the codec.

## Framing

- BEP says: after the handshake comes a never-ending stream of length
  prefixes and messages. A message of length zero is a keep-alive and is
  ignored. Keep-alives are generally sent every two minutes, though timeouts
  can be shorter when data is expected.
- BEP says: every non-keep-alive message starts with one byte giving its
  type.
- Our decision: a frame is a four-byte big-endian length followed by that
  many bytes, and the length includes the type byte.
- Our decision: a declared length above `MAX_FRAME_BYTES` (1 MiB) is a typed
  error before any allocation. The largest frame item 5 can need is a
  full bitfield: `ceil(MAX_PIECE_COUNT / 8) = 104,858` payload bytes.
- Our decision: decoding takes a byte slice and returns one message plus the
  number of bytes consumed, so pipelined frames stay in the caller's buffer.
  A partial frame is `Incomplete { needed }`, where `needed` is the total size
  of the frame including its prefix.
- Our decision: an unknown type byte is `UnknownMessage { id }`. Extension
  message IDs, including BEP 10, are unknown in item 5, and the connection
  closes.
- Our decision: a frame with the wrong payload size for its type is a typed
  error. Payloads are never truncated or zero-padded.
- Our decision: every encode is canonical: one frame for one message, fixed
  width integers in big-endian order, and no trailing bytes.

## Messages

| ID | Name | Payload | Our validation |
|---|---|---|---|
| 0 | choke | none | none |
| 1 | unchoke | none | none |
| 2 | interested | none | none |
| 3 | not interested | none | none |
| 4 | have | piece index, u32 | any index; the peer state rejects indexes outside the torrent |
| 5 | bitfield | raw bits, one bit per piece | raw bytes, no length check here; the peer state checks the length and trailing bits |
| 6 | request | index, begin, length, u32 each | length in `1..=MAX_BLOCK_BYTES`, `begin + length` must not overflow |
| 7 | piece | index, begin, block | block in `1..=MAX_BLOCK_BYTES`, `begin + block.len()` must not overflow |
| 8 | cancel | same as request | same as request |

- BEP says: `bitfield` is only ever sent as the first message, each set bit
  is a piece the sender has, the first byte holds indices 0-7 from high bit to
  low bit, and spare bits at the end are zero.
- BEP says: a downloader with nothing yet may skip the `bitfield` message.
- BEP says: `have` reports one piece index that the sender completed and
  hash-checked.
- BEP says: `request` length is generally a power of two, is 16 KiB in
  current implementations, and implementations close connections that request
  more than that.
- BEP says: `cancel` has the same payload as `request` and is used in endgame
  mode.
- BEP says: `piece` messages are correlated with requests implicitly, and an
  unexpected piece can arrive after a quick choke/unchoke.
- Our decision: `request` and `cancel` lengths are not required to be powers
  of two; they must be nonzero and at most 16 KiB.
- Our decision: `begin + length` is checked for overflow in the codec because
  a wrapped sum would silently pass a later bounds check. The piece layer
  still checks the range against the actual piece length.
- Our decision: a zero-length `piece` block is rejected; it cannot carry
  data, and accepting it would only exercise assembler edge cases.
- Our decision: a `bitfield` frame with an empty payload is structurally
  valid. It sets no bits and the peer state treats it as "nothing yet".
- Our decision: `Message::encode` validates the same limits as decoding, so
  the encoder cannot emit a frame that our own decoder would reject.

## Limits

| Limit | Constant | Value |
|---|---|---|
| Handshake | `HANDSHAKE_LENGTH` | 68 bytes |
| Declared frame length (payload, including type byte) | `MAX_FRAME_BYTES` | 1 MiB |
| One request or piece block | `MAX_BLOCK_BYTES` | 16 KiB |

## Errors

- Our decision: malformed input produces a typed `thiserror` error; the
  codecs never panic and never repair input.
- Our decision: the handshake and the frame stream get separate error enums,
  `HandshakeError` and `MessageError`, so the connection task can distinguish
  a bad handshake from a bad frame.
- Our decision: the handshake and frame decoders get fuzz targets
  (`peer_handshake`, `peer_frame`) because both parse untrusted bytes.

## Test vectors

- Our decision: the handshake tests build messages in code and assert the
  exact 68 bytes, including the reserved field, rather than committing
  captured traffic.
- Our decision: the message tests cover every type ID, every wrong payload
  size, the frame cap boundary, and the block length boundary.
